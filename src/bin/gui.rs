#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]
//! GUI binary of the 1C clone.
//!
//! This root keeps shared data types, geometry/skin helpers and the `App`
//! struct. Feature code is split into modules under `src/bin/gui/`:
//! * `app_lifecycle.rs` — background base load, initialisation, snapshots;
//! * `app_ui.rs` — `eframe::App::ui` window splitter/panel resize;
//! * `enterprise.rs` — 1C:Enterprise mode (home, catalogs, documents, forms);
//! * `enterprise_shell.rs` — data-driven enterprise shell (login, section panel, start/section pages) for real configurations with subsystem metadata;
//! * `designer_tree.rs` — cached configuration tree and property models;
//! * `designer_actions.rs`, `designer_props.rs` — tree actions, inline editing;
//! * `designer_editor.rs`, `designer_object_editor.rs` — object/module editors;
//! * `designer_project.rs`, `designer_bar.rs` — project file ops, menus/dialogs;
//! * `designer_ui.rs` — configurator shell painting;
//! * `tests.rs` — GUI unit tests.
// Geometry/colours measured live from the original (see rea-1c/REPORT.md):
// title h=30 #FBED9E; sections h=68; light band #FFFFD9 h=54; tabs 142/137;
// docList Создать white w=77 border 178 at x=12, post icon x=98 w=30;
// docItem buttons h=24 (Провести и закрыть yellow w=160), Номер/Дата separate
// lines (pitch 33), table header h=28 no vertical dividers, row pitch 28,
// column proportions 5.2/67.5/7.4/6.4/6.4/rest.
use remove_1c::api::{ApplyMode, Session};
use remove_1c::apply_config::ApplyReport;
use remove_1c::core::Value;
use remove_1c::designer::editor;
use remove_1c::designer::obj_editor::{self, ObjAction, ObjTabId};
use remove_1c::designer::model::{
    AccKind, AttrDef, ConfigModel, FormKind as DFormKind, ModelError, ObjectRef, TabularDef,
    TypeDef as DType,
};
use remove_1c::designer::project::{default_recent_path, Project, RecentProjects};
use remove_1c::forms::managed::{AppearanceFormat, GroupKind};
use remove_1c::forms::managed::resolve_condition_value;
use remove_1c::forms::{
    ChoiceForm, CompareOp, ElementKind, FormModel, ItemForm, ListColumn, ListFilter, ListForm,
    ListRow, ListSettings, RegisterListForm,
};
use remove_1c::lang::debug_session::{DebugEvent, DebugSession};
use remove_1c::lang::DebugCommand;
use remove_1c::meta::config_edit::rewrite_configuration_in_file;
use remove_1c::meta::rights::Right;
use remove_1c::meta::{Attribute, AttributeRole, Configuration, FormKind, MetadataObject, ObjectKind, TypeDef};
use remove_1c::query::builder::JoinKind;
use remove_1c::query::constructor::QueryConstructor;
use remove_1c::ui::designer_skin::{self, TreeIcon};
use remove_1c::ui::kit::*;
use remove_1c::ui::skin::*;
use remove_1c::{fmt_money, fmt_num};
use eframe::egui;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

mod launcher;

#[path = "gui/app_lifecycle.rs"]
mod app_lifecycle;
#[path = "gui/app_ui.rs"]
mod app_ui;
#[path = "gui/designer_actions.rs"]
mod designer_actions;
#[path = "gui/designer_bar.rs"]
mod designer_bar;
#[path = "gui/designer_editor.rs"]
mod designer_editor;
#[path = "gui/designer_object_editor.rs"]
mod designer_object_editor;
#[path = "gui/designer_project.rs"]
mod designer_project;
#[path = "gui/designer_props.rs"]
mod designer_props;
#[path = "gui/designer_tree.rs"]
mod designer_tree;
#[path = "gui/designer_ui.rs"]
mod designer_ui;
#[path = "gui/enterprise.rs"]
mod enterprise;
#[path = "gui/enterprise_shell.rs"]
mod enterprise_shell;
#[path = "gui/enterprise_state.rs"]
mod enterprise_state;
#[path = "gui/report_ui.rs"]
mod report_ui;
#[path = "gui/settings_window.rs"]
mod settings_window;
#[path = "gui/view_cache.rs"]
mod view_cache;

#[cfg(test)]
#[path = "gui/tests.rs"]
mod tests;

/// Prepared startup state of a loaded session (project applied, data snapshot
/// overlaid, form extensions loaded, command list built). Computed on the
/// loader thread so the UI thread only installs the result.
pub(crate) struct PreparedSession {
    pub enterprise_commands: Vec<EnterpriseCommand>,
    pub enterprise_commands_sig: u64,
    pub save_notice: Option<(String, String)>,
    pub snapshot_path: Option<PathBuf>,
    pub enterprise_state_path: Option<PathBuf>,
    pub env_project: Option<String>,
    pub work_project: Option<PathBuf>,
}

/// Result of the background loader: an opened session plus everything that
/// used to run synchronously on the UI thread in `initialize`.
pub(crate) struct LoadedBase {
    pub session: Session,
    pub design_model: Option<ConfigModel>,
    pub prepared: PreparedSession,
}

/// A session being loaded on a background thread: the UI stays responsive and
/// paints a loading screen until the loader thread sends the session back.
struct AppLoad {
    rx: std::sync::mpsc::Receiver<Result<LoadedBase, String>>,
    started: std::time::Instant,
    label: String,
    path: String,
}

/// Parses conditional-appearance colors: `#RRGGBB` / `RRGGBB`, 1C web color
/// names (`web:Red`, `web:DarkGreen`, ...) and a few standard style colors
/// (`style:NegativeTextColor`). Unknown palette/style references yield `None`
/// so the caller keeps its default color.
fn parse_ui_color(text: Option<&str>) -> Option<egui::Color32> {
    let text = text?.trim();
    if let Some(name) = text.strip_prefix("web:") {
        let rgb = match name.to_ascii_lowercase().as_str() {
            "black" => (0x00, 0x00, 0x00),
            "white" => (0xFF, 0xFF, 0xFF),
            "red" => (0xFF, 0x00, 0x00),
            "green" => (0x00, 0x80, 0x00),
            "blue" => (0x00, 0x00, 0xFF),
            "yellow" => (0xFF, 0xFF, 0x00),
            "orange" => (0xFF, 0xA5, 0x00),
            "purple" => (0x80, 0x00, 0x80),
            "gray" | "grey" => (0x80, 0x80, 0x80),
            "lightgray" | "lightgrey" => (0xD3, 0xD3, 0xD3),
            "darkgray" | "darkgrey" => (0xA9, 0xA9, 0xA9),
            "mediumgray" => (0xB0, 0xB0, 0xB0),
            "silver" => (0xC0, 0xC0, 0xC0),
            "maroon" => (0x80, 0x00, 0x00),
            "olive" => (0x80, 0x80, 0x00),
            "lime" | "limegreen" => (0x00, 0xFF, 0x00),
            "teal" => (0x00, 0x80, 0x80),
            "navy" => (0x00, 0x00, 0x80),
            "aqua" | "cyan" => (0x00, 0xFF, 0xFF),
            "fuchsia" | "magenta" => (0xFF, 0x00, 0xFF),
            "brown" => (0xA5, 0x2A, 0x2A),
            "sienna" => (0xA0, 0x52, 0x2D),
            "saddlebrown" => (0x8B, 0x45, 0x13),
            "crimson" => (0xDC, 0x14, 0x3C),
            "darkgreen" => (0x00, 0x64, 0x00),
            "darkorange" => (0xFF, 0x8C, 0x00),
            "darkgoldenrod" => (0xB8, 0x86, 0x0B),
            "darkcyan" => (0x00, 0x8B, 0x8B),
            "darksalmon" => (0xE9, 0x96, 0x7A),
            "indianred" => (0xCD, 0x5C, 0x5C),
            "steelblue" => (0x46, 0x82, 0xB4),
            "gold" => (0xFF, 0xD7, 0x00),
            "goldenrod" => (0xDA, 0xA5, 0x20),
            "dodgerblue" => (0x1E, 0x90, 0xFF),
            "forestgreen" => (0x22, 0x8B, 0x22),
            "firebrick" => (0xB2, 0x22, 0x22),
            "rosybrown" => (0xBC, 0x8F, 0x8F),
            "lightblue" => (0xAD, 0xD8, 0xE6),
            "lightgreen" => (0x90, 0xEE, 0x90),
            "lightyellow" => (0xFF, 0xFF, 0xE0),
            "lightpink" => (0xFF, 0xB6, 0xC1),
            "lightcoral" => (0xF0, 0x80, 0x80),
            "pink" => (0xFF, 0xC0, 0xCB),
            "violet" => (0xEE, 0x82, 0xEE),
            "turquoise" => (0x40, 0xE0, 0xD0),
            "darkred" => (0x8B, 0x00, 0x00),
            "darkblue" => (0x00, 0x00, 0x8B),
            "darkviolet" => (0x94, 0x00, 0xD3),
            "darkolivegreen" => (0x55, 0x6B, 0x2F),
            "darkmagenta" => (0x8B, 0x00, 0x8B),
            _ => return None,
        };
        return Some(egui::Color32::from_rgb(rgb.0, rgb.1, rgb.2));
    }
    if let Some(name) = text.strip_prefix("style:") {
        return match name.to_ascii_lowercase().as_str() {
            "negativetextcolor" | "errorcolor" => {
                Some(egui::Color32::from_rgb(0xC0, 0x20, 0x20))
            }
            "warningtextcolor" => Some(egui::Color32::from_rgb(0xB8, 0x60, 0x00)),
            "positivetextcolor" => {
                Some(egui::Color32::from_rgb(0x20, 0x80, 0x20))
            }
            _ => None,
        };
    }
    let text = text.trim_start_matches('#');
    if text.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&text[0..2], 16).ok()?;
    let g = u8::from_str_radix(&text[2..4], 16).ok()?;
    let b = u8::from_str_radix(&text[4..6], 16).ok()?;
    Some(egui::Color32::from_rgb(r, g, b))
}

fn appearance_text_color(format: &AppearanceFormat) -> Option<egui::Color32> {
    parse_ui_color(format.text_color.as_deref())
}

fn appearance_back_color(format: &AppearanceFormat) -> Option<egui::Color32> {
    parse_ui_color(format.back_color.as_deref())
}

fn appearance_hidden(format: &AppearanceFormat) -> bool {
    format.visible == Some(false) || format.show == Some(false)
}

/// Text displayed for an element/cell after `Текст` conditional appearance
/// (a literal or a `dcscor:Field` reference resolved in `values`).
fn appearance_display_text(
    format: &AppearanceFormat,
    values: &BTreeMap<String, Value>,
    original: &str,
) -> String {
    if let Some(field) = format.text_field.as_deref() {
        if let Some(value) = resolve_condition_value(values, field) {
            return value.to_1c_string();
        }
    }
    if let Some(text) = format.text.as_deref() {
        return text.to_string();
    }
    original.to_string()
}

#[derive(Clone, Default)]
struct GuiLine {
    nom: String,
    price: f64,
    qty: f64,
    discount: f64,
    sum: f64,
}

/// Text of one list cell for a form-model column, matching the column key
/// (`Дата`), full layout data path (`Список.Дата`) and layout element name.
fn list_row_cell(row: &ListRow, column: &ListColumn) -> String {
    let mut text = report_ui::list_cell_text(row, &column.key);
    if text.is_empty() && !column.data_path.eq_ignore_ascii_case(&column.key) {
        text = report_ui::list_cell_text(row, &column.data_path);
    }
    if text.is_empty() && !column.name.eq_ignore_ascii_case(&column.key) {
        text = report_ui::list_cell_text(row, &column.name);
    }
    text
}

/// Paints the list table header from the model columns and returns clickable
/// column header rectangles (for click-to-sort) with their column keys.
fn paint_list_header<F: Fn(&str) -> Option<bool>>(
    p: &egui::Painter,
    x: f32,
    ty: f32,
    w: f32,
    columns: &[ListColumn],
    widths: &[f32],
    sort_dir: F,
) -> Vec<(egui::Rect, String)> {
    p.rect_filled(
        egui::Rect::from_min_size(egui::pos2(x, ty), egui::vec2(w, 28.0)),
        0.0,
        HDR_FILL,
    );
    p.line_segment(
        [egui::pos2(x, ty + 27.0), egui::pos2(x + w, ty + 27.0)],
        egui::Stroke::new(1.0, BTN_BORDER_A0),
    );
    let mut hits = Vec::with_capacity(columns.len());
    let mut cx = x;
    for (ci, column) in columns.iter().enumerate() {
        let cw = widths.get(ci).copied().unwrap_or(0.0);
        if ci > 0 {
            p.line_segment(
                [egui::pos2(cx, ty), egui::pos2(cx, ty + 28.0)],
                egui::Stroke::new(1.0, egui::Color32::from_rgb(0xCC, 0xCC, 0xCC)),
            );
        }
        let rect = egui::Rect::from_min_size(egui::pos2(cx, ty), egui::vec2(cw, 28.0));
        hits.push((rect, column.key.clone()));
        let arrow = match sort_dir(&column.key) {
            Some(true) => "▲",
            Some(false) => "▼",
            None => "",
        };
        let arrow_w = if arrow.is_empty() { 0.0 } else { 16.0 };
        let label = fit_text_ellipsis(p, column.header(), (cw - 16.0 - arrow_w).max(8.0));
        text(p, cx + 8.0, ty + 6.0, &label, 13.0, egui::Color32::BLACK);
        if !arrow.is_empty() {
            text(p, cx + cw - 18.0, ty + 5.0, arrow, 13.0, egui::Color32::BLACK);
        }
        cx += cw;
    }
    hits
}

#[derive(Clone, Default)]
struct DocRowView {
    date: String,
    number: String,
    posted: bool,
}

// ---- Enterprise command interface -----------------------------------------
// The bands and lists are driven by the running configuration: every catalog,
// document and register becomes one command instead of the fixed
// Заказы/Номенклатура pair. Documents come first, then catalogs, then
// registers, each group in configuration order, so the demo base keeps the
// measured Заказы, Номенклатура order.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EnterpriseObjectKind {
    Catalog,
    Document,
    Register,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct EnterpriseCommand {
    name: String,
    title: String,
    kind: EnterpriseObjectKind,
}

/// Which list screen an object kind is drawn by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListScreen {
    Documents,
    Catalogs,
    Registers,
}

fn object_command_kind(kind: &ObjectKind) -> Option<EnterpriseObjectKind> {
    match kind {
        ObjectKind::Catalog => Some(EnterpriseObjectKind::Catalog),
        ObjectKind::Document => Some(EnterpriseObjectKind::Document),
        ObjectKind::AccumulationRegister | ObjectKind::InformationRegister => {
            Some(EnterpriseObjectKind::Register)
        }
        _ => None,
    }
}

fn list_screen(kind: &ObjectKind) -> ListScreen {
    match kind {
        ObjectKind::Document => ListScreen::Documents,
        ObjectKind::AccumulationRegister | ObjectKind::InformationRegister => {
            ListScreen::Registers
        }
        _ => ListScreen::Catalogs,
    }
}

/// Commands of the enterprise interface, grouped documents → catalogs →
/// registers, each group in configuration order.
fn enterprise_commands(config: &Configuration) -> Vec<EnterpriseCommand> {
    let mut out = Vec::new();
    for group in [
        EnterpriseObjectKind::Document,
        EnterpriseObjectKind::Catalog,
        EnterpriseObjectKind::Register,
    ] {
        for obj in &config.objects {
            if object_command_kind(&obj.kind) == Some(group) {
                let title = if obj.synonym.trim().is_empty() {
                    obj.name.clone()
                } else {
                    obj.synonym.clone()
                };
                out.push(EnterpriseCommand {
                    name: obj.name.clone(),
                    title,
                    kind: group,
                });
            }
        }
    }
    out
}

/// Cheap signature of the configuration objects that define the enterprise
/// command list (name, synonym, command kind). Used to cache
/// `enterprise_commands` per configuration revision.
fn enterprise_commands_signature(config: &Configuration) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    config.objects.len().hash(&mut h);
    for obj in &config.objects {
        obj.name.hash(&mut h);
        obj.synonym.hash(&mut h);
        let kind = match object_command_kind(&obj.kind) {
            Some(EnterpriseObjectKind::Document) => 1u8,
            Some(EnterpriseObjectKind::Catalog) => 2u8,
            Some(EnterpriseObjectKind::Register) => 3u8,
            None => 0u8,
        };
        kind.hash(&mut h);
    }
    h.finish()
}

/// Horizontal positions of the command links in the band: measured start x=18
/// and 24px gap between links (Заказы at 18, Номенклатура at 86 for the demo
/// text widths 44 and 86).
fn layout_command_links(widths: &[f32]) -> Vec<f32> {
    let mut out = Vec::with_capacity(widths.len());
    let mut x = 18.0;
    for width in widths {
        out.push(x);
        x += *width + 24.0;
    }
    out
}

/// Command under a click, if any (links are hit by their text rectangle).
fn command_at<'a>(
    rects: &'a [(egui::Rect, EnterpriseCommand)],
    pos: egui::Pos2,
) -> Option<&'a EnterpriseCommand> {
    rects
        .iter()
        .find(|(rect, _)| rect.contains(pos))
        .map(|(_, cmd)| cmd)
}

/// Standard identity columns used when a list form model has no table at all
/// (legacy/demo fallback, mirrors the historical GUI list columns).
fn standard_list_column_specs() -> Vec<ListColumn> {
    ["Код", "Наименование", "Дата", "Номер", "Проведен", "Комментарий"]
        .iter()
        .map(|name| ListColumn {
            name: (*name).to_string(),
            data_path: (*name).to_string(),
            key: (*name).to_string(),
            title: (*name).to_string(),
            visible: true,
            width: None,
            checkbox: false,
        })
        .collect()
}

/// Column specs of a list form: visible layout columns from the form model,
/// falling back to the standard identity columns when the model has no table.
fn list_column_specs(model: &FormModel) -> Vec<ListColumn> {
    let columns = model.visible_list_columns();
    if !columns.is_empty() {
        return columns;
    }
    standard_list_column_specs()
}

/// Pixel widths of list columns: explicit layout widths when present, otherwise
/// sensible weights per standard field name, scaled to the available width.
fn list_column_widths(columns: &[ListColumn], total_w: f32) -> Vec<f32> {
    if columns.is_empty() {
        return Vec::new();
    }
    let total_w = total_w.max(80.0);
    let weights: Vec<f32> = columns
        .iter()
        .map(|column| {
            if let Some(width) = column.width {
                if width > 0.0 {
                    return width as f32;
                }
            }
            let key = column.key.to_lowercase();
            let key = key.rsplit('.').next().unwrap_or(key.as_str());
            match key {
                "дата" | "date" => 150.0,
                "номер" | "number" => 110.0,
                "проведен" | "posted" => 80.0,
                "код" | "code" => 95.0,
                "наименование" | "description" => 300.0,
                "комментарий" | "comment" => 170.0,
                _ => 130.0,
            }
        })
        .collect();
    let sum: f32 = weights.iter().sum::<f32>().max(1.0);
    weights
        .into_iter()
        .map(|weight| (weight / sum) * total_w)
        .collect()
}

/// Display headers of a list form's columns (layout titles when available).
#[allow(dead_code)]
fn list_columns(model: &FormModel) -> Vec<String> {
    list_column_specs(model)
        .iter()
        .map(|column| column.header().to_string())
        .collect()
}

// ---- Configurator tree ------------------------------------------------------
// The tree is rebuilt from the running configuration every frame; only the
// expansion state is kept in the App. Rows are (key, label, level, icon, ...).
const TREE_ROW_H: f32 = 19.0;

#[derive(Clone)]
struct DRow {
    key: String,
    label: String,
    level: u8,
    icon: TreeIcon,
    expandable: bool,
    expanded: bool,
}

// Property panel content: section header, label/value row, plain value or an
// editable row. Editable rows carry the field they edit so clicks and keys can
// address the model through `designer_focus`.
#[derive(Clone)]
enum PLine {
    Section(String),
    Pair(String, String),
    Note(String),
    Edit {
        field: PropField,
        label: String,
        value: String,
    },
    Module {
        field: PropField,
        label: String,
        text: String,
    },
    Type {
        label: String,
        value: String,
    },
    /// Read-only value with a dropdown (form kind selector).
    Choice {
        label: String,
        value: String,
    },
    /// Inline warning of the last edit (e.g. an unresolved data path).
    Warning(String),
    Check {
        label: String,
        checked: bool,
    },
    Buttons(Vec<(PropAction, String)>),
    /// Clickable reference to another tree node (attribute/tabular/form list).
    Item {
        key: String,
        label: String,
        value: String,
    },
}

/// Editable text field of the properties panel.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PropField {
    ObjectSynonym,
    AttrName,
    AttrSynonym,
    TabName,
    TabSynonym,
    FormName,
    FormSynonym,
    FormElementName,
    FormElementKind,
    FormElementDataPath,
    FormElementTitle,
    ObjectModule,
    FormModule,
}

impl PropField {
    fn is_module(self) -> bool {
        matches!(self, PropField::ObjectModule | PropField::FormModule)
    }
}

/// Button of the properties panel.
#[derive(Clone, PartialEq, Eq)]
enum PropAction {
    AddAttribute,
    RemoveAttribute,
    RenameAttribute,
    AddTabular,
    RemoveTabular,
    RenameTabular,
    AddTabularAttribute,
    AddForm,
    RemoveForm,
    AddFormElement,
    RemoveFormElement,
    ToggleRequired,
    ApplyModule,
}

/// Where a properties-panel tree key points in the project model.
#[derive(Clone)]
enum NodeTarget {
    Object(ObjectRef),
    Attribute {
        object: ObjectRef,
        section: Option<String>,
        attribute: String,
    },
    Tabular {
        object: ObjectRef,
        section: String,
    },
    Form {
        object: ObjectRef,
        form: String,
    },
    FormElement {
        object: ObjectRef,
        form: String,
        element: String,
    },
    /// Verbatim-preserved object (enumeration, constant, report, ...).
    PreservedObject {
        name: String,
    },
    /// Attribute of a verbatim-preserved object.
    PreservedAttribute {
        object: String,
        attribute: String,
    },
    /// Tabular section of a verbatim-preserved object.
    PreservedTabular {
        object: String,
        section: String,
    },
    /// Attribute of a preserved object's tabular section.
    PreservedTabularAttribute {
        object: String,
        section: String,
        attribute: String,
    },
    /// Form of a verbatim-preserved object.
    PreservedForm {
        object: String,
        form: String,
    },
    /// Layout element of a preserved object's form.
    PreservedFormElement {
        object: String,
        form: String,
        element: String,
    },
}

/// Hit rectangles collected while drawing the properties panel; the click
/// handler uses them after the panel (and any type menu) is painted.
struct PropsHit {
    rect: egui::Rect,
    close: egui::Rect,
    editor_btn: egui::Rect,
    fields: Vec<(egui::Rect, PropField, String)>,
    actions: Vec<(egui::Rect, PropAction)>,
    nodes: Vec<(egui::Rect, String)>,
    type_row: Option<egui::Rect>,
    type_entries: Vec<(egui::Rect, DType)>,
    kind_row: Option<egui::Rect>,
    kind_entries: Vec<(egui::Rect, DFormKind)>,
}

impl Default for PropsHit {
    fn default() -> Self {
        PropsHit {
            rect: egui::Rect::NOTHING,
            close: egui::Rect::NOTHING,
            editor_btn: egui::Rect::NOTHING,
            fields: Vec::new(),
            actions: Vec::new(),
            nodes: Vec::new(),
            type_row: None,
            type_entries: Vec::new(),
            kind_row: None,
            kind_entries: Vec::new(),
        }
    }
}

/// Inline field being edited in the object-editor window.
#[derive(Clone, PartialEq, Eq)]
enum EditorFocus {
    /// Field on the «Основные» page (stable key from `MainFieldId::key`).
    Main(String),
    /// Field on another tab (`set_tab_field` id).
    Tab { tab: ObjTabId, field: String },
}

#[derive(Clone)]
enum EditorAddAction {
    Attribute,
    TabularSection,
    TabularAttribute(String),
    Form,
    Dimension,
    Resource,
}

#[derive(Clone)]
enum EditorRemoveAction {
    Attribute(String),
    TabularSection(String),
    TabularAttribute(String, String),
    Form(String),
    Dimension(String),
    Resource(String),
}

#[derive(Clone, Copy)]
enum EditorMenuItem {
    OpenModule,
    DeleteObject,
    CloseWindow,
}

/// Module source of an object when editable through the project model or a
/// decodable preserved metadata snapshot; `None` when this kind has no module.
fn object_module_source(project: &Project, object: &str) -> Option<String> {
    let model = &project.model;
    if let Some(c) = model.catalog(object) {
        return Some(c.module.clone());
    }
    if let Some(d) = model.document(object) {
        return Some(d.module.clone());
    }
    model
        .preserved_object(object)
        .and_then(|p| p.to_metadata_arc())
        .map(|meta| meta.module.clone())
}

/// Write an object module back into the project (modeled catalogs/documents
/// or a preserved metadata snapshot), marking the project dirty on success.
fn set_object_module_source(project: &mut Project, object: &str, source: &str) -> Result<(), String> {
    if project.model.catalog(object).is_some() {
        editor::set_object_module(project, &ObjectRef::catalog(object), source)
            .map_err(|e| e.to_string())
    } else if project.model.document(object).is_some() {
        editor::set_object_module(project, &ObjectRef::document(object), source)
            .map_err(|e| e.to_string())
    } else if project.model.preserved_object(object).is_some() {
        editor::set_preserved_object_module(project, object, source).map_err(|e| e.to_string())
    } else {
        Err(format!(
            "Модуль объекта «{}» не поддерживается для этого вида метаданных",
            object
        ))
    }
}

/// Clickable geometry of the object-editor child window, collected while
/// painting and consumed by `handle_object_editor_click`.
struct EditorHit {
    rect: egui::Rect,
    title_rect: egui::Rect,
    min_btn: egui::Rect,
    max_btn: egui::Rect,
    close_btn: egui::Rect,
    tabs: Vec<(egui::Rect, usize)>,
    /// (rect, focus, value, editable, note)
    fields: Vec<(egui::Rect, EditorFocus, String, bool, String)>,
    rows: Vec<(egui::Rect, usize, usize, String)>,
    remove_buttons: Vec<(egui::Rect, EditorRemoveAction)>,
    add_buttons: Vec<(egui::Rect, EditorAddAction)>,
    prev: egui::Rect,
    next: egui::Rect,
    prev_enabled: bool,
    next_enabled: bool,
    close_bottom: egui::Rect,
    help: egui::Rect,
    actions_btn: egui::Rect,
    actions_menu: egui::Rect,
    action_items: Vec<(egui::Rect, EditorMenuItem)>,
    pane: egui::Rect,
    /// Subsystem tree expander hits in the object editor «Подсистемы» tab.
    sub_toggles: Vec<(egui::Rect, String)>,
}

impl Default for EditorHit {
    fn default() -> Self {
        EditorHit {
            rect: egui::Rect::NOTHING,
            title_rect: egui::Rect::NOTHING,
            min_btn: egui::Rect::NOTHING,
            max_btn: egui::Rect::NOTHING,
            close_btn: egui::Rect::NOTHING,
            tabs: Vec::new(),
            fields: Vec::new(),
            rows: Vec::new(),
            remove_buttons: Vec::new(),
            add_buttons: Vec::new(),
            prev: egui::Rect::NOTHING,
            next: egui::Rect::NOTHING,
            prev_enabled: false,
            next_enabled: false,
            close_bottom: egui::Rect::NOTHING,
            help: egui::Rect::NOTHING,
            actions_btn: egui::Rect::NOTHING,
            actions_menu: egui::Rect::NOTHING,
            action_items: Vec::new(),
            pane: egui::Rect::NOTHING,
            sub_toggles: Vec::new(),
        }
    }
}

// ---- Configurator project management ---------------------------------------
// The "Файл" menu is data-driven like the enterprise "Еще" menus: rows are
// rebuilt every frame from the project state, so recently opened projects show
// up without touching any measured geometry.
#[derive(Clone, PartialEq, Eq)]
enum FileAction {
    New,
    Open,
    Save,
    SaveAs,
    OpenRecent(PathBuf),
    /// Apply the project model to the running database («Применить
    /// конфигурацию базы данных», modeled on the designer's F7 update).
    ApplyConfig,
    /// Save the session data and the project configuration into an infobase
    /// copy («Сохранить конфигурацию в базу...»).
    SaveConfigToBase,
    /// Start «1С:Предприятие» in this process with the project model.
    LaunchEnterprise,
}

enum FileRow {
    Sep,
    Action(FileAction, String),
    Header(String),
    Hint(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DialogAction {
    Open,
    SaveAs,
    /// «Сохранить конфигурацию в базу...»: prompt for the target copy.
    SaveConfigToBase,
}

/// Inline path prompt (the GUI has no native file dialog).
struct PathDialog {
    action: DialogAction,
    text: String,
    error: Option<String>,
}

const FILE_MENU_W: f32 = 340.0;

fn file_action_hint(action: &FileAction) -> &'static str {
    match action {
        FileAction::New => "Ctrl+N",
        FileAction::Open => "Ctrl+O",
        FileAction::Save => "Ctrl+S",
        FileAction::SaveAs | FileAction::OpenRecent(_) => "",
        // No key handling yet: the hints would promise shortcuts that do not work.
        FileAction::ApplyConfig | FileAction::SaveConfigToBase | FileAction::LaunchEnterprise => "",
    }
}

/// One-line summary of an apply for the toast: added/removed/changed objects
/// and attributes (plus modules, forms and dropped posting rules when nonzero).
fn apply_summary(report: &ApplyReport) -> String {
    let m = &report.migration;
    let mut parts: Vec<String> = Vec::new();
    if !m.added_objects.is_empty() {
        parts.push(format!("добавлено объектов: {}", m.added_objects.len()));
    }
    if !m.removed_objects.is_empty() {
        parts.push(format!("удалено объектов: {}", m.removed_objects.len()));
    }
    if !report.changed_objects.is_empty() {
        parts.push(format!("изменено объектов: {}", report.changed_objects.len()));
    }
    if !m.added_attributes.is_empty() {
        parts.push(format!("добавлено реквизитов: {}", m.added_attributes.len()));
    }
    if !m.removed_attributes.is_empty() {
        parts.push(format!("удалено реквизитов: {}", m.removed_attributes.len()));
    }
    if !report.changed_attributes.is_empty() {
        parts.push(format!("изменено реквизитов: {}", report.changed_attributes.len()));
    }
    if report.applied_modules > 0 {
        parts.push(format!("модулей: {}", report.applied_modules));
    }
    if report.applied_forms > 0 {
        parts.push(format!("форм: {}", report.applied_forms));
    }
    if m.dropped_posting_rules > 0 {
        parts.push(format!("правил проведения удалено: {}", m.dropped_posting_rules));
    }
    // Merge-style applies keep base objects the project does not mention;
    // full synchronization has nothing kept (the field stays 0).
    if report.kept_objects > 0 {
        parts.push(format!("оставлено объектов: {}", report.kept_objects));
    }
    if parts.is_empty() {
        "изменений нет".to_string()
    } else {
        parts.join(", ")
    }
}

/// Objects described by an editable model (catalogs, documents and both
/// register kinds), used to compare a project with the running base.
fn model_object_count(model: &ConfigModel) -> usize {
    model.catalogs.len()
        + model.documents.len()
        + model.accumulation_registers.len()
        + model.information_registers.len()
}

/// Default mode of the apply confirmation: a project smaller than the base
/// probably describes only part of it, so merging is the safe default; an
/// equal or larger project defaults to a full synchronization.
fn default_apply_mode(project_objects: usize, base_objects: usize) -> ApplyMode {
    if project_objects < base_objects {
        ApplyMode::Merge
    } else {
        ApplyMode::Full
    }
}

/// Preview of an apply shown inside the confirmation dialog.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ApplyPreview {
    /// Short Russian summary of the diff (`ConfigDiff::summary`).
    summary: String,
    /// Applying would lose stored data or a posting rule.
    destructive: bool,
    /// The preview failed: shown in red and Да is disabled.
    error: Option<String>,
}

/// What a click on Да does in the current dialog state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ApplyYes {
    /// The preview failed: the button is disabled.
    Ignore,
    /// Destructive change: the first click only asks for confirmation.
    Arm,
    /// Apply now.
    Apply,
}

/// Simple measured-style safeguard for destructive applies: the first Да click
/// only arms the confirmation (the dialog text turns into the red
/// «Подтвердите разрушительные изменения»), the second one applies. A preview
/// error disables Да entirely.
fn apply_yes_action(preview: &ApplyPreview, armed: bool) -> ApplyYes {
    if preview.error.is_some() {
        ApplyYes::Ignore
    } else if preview.destructive && !armed {
        ApplyYes::Arm
    } else {
        ApplyYes::Apply
    }
}

/// Lines of the preview block as (text, red). The summary keeps one line per
/// non-zero count; a destructive change adds a red warning (or, once armed,
/// the red confirmation request); an error replaces everything with one red
/// line.
fn apply_preview_lines(preview: &ApplyPreview, armed: bool) -> Vec<(String, bool)> {
    if let Some(error) = &preview.error {
        return vec![(format!("Ошибка: {}", error), true)];
    }
    let mut lines: Vec<(String, bool)> = preview
        .summary
        .lines()
        .map(|line| (line.to_string(), false))
        .collect();
    if preview.destructive {
        let warning = if armed {
            "Подтвердите разрушительные изменения"
        } else {
            "Есть разрушительные изменения: данные могут быть потеряны"
        };
        lines.push((warning.to_string(), true));
    }
    lines
}

/// After a successful apply the project is saved (and thus its dirty flag
/// cleared) only when it already has a file. A never-saved project stays dirty:
/// applying to the database does not choose a project file for the user.
fn save_project_after_apply(project: &Project) -> bool {
    project.path.is_some()
}

/// Shorten a long path for a menu row, keeping the (most useful) tail.
fn ellipsize(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let tail: String = text.chars().skip(count - (max_chars - 1)).collect();
    format!("…{}", tail)
}

// Geometry of the inline path prompt, shared by drawing and hit-testing.
/// Geometry of the configurator Help/About dialog (centered 560x340).
fn designer_info_rect(x: f32, y: f32, w: f32, bottom: f32) -> egui::Rect {
    let dw = 560.0f32.min((w - 8.0).max(200.0));
    let dh = 340.0f32.min((bottom - y - 8.0).max(200.0));
    egui::Rect::from_min_size(
        egui::pos2(x + (w - dw) / 2.0, y + ((bottom - y) - dh) / 2.0),
        egui::vec2(dw, dh),
    )
}

/// «Настройка правил поддержки» dialog (configuration → Поддержка).
fn support_dialog_rect(x: f32, y: f32, w: f32, bottom: f32) -> egui::Rect {
    let dw = 590.0f32.min((w - 16.0).max(320.0));
    let dh = 372.0f32.min((bottom - y - 16.0).max(280.0));
    egui::Rect::from_min_size(
        egui::pos2(x + (w - dw) / 2.0, y + ((bottom - y) - dh) / 2.0),
        egui::vec2(dw, dh),
    )
}

fn support_radio_rect(dlg: egui::Rect, group: usize, idx: usize) -> egui::Rect {
    let row_y = dlg.top() + 66.0 + group as f32 * 134.0 + 26.0 + idx as f32 * 22.0;
    egui::Rect::from_min_size(
        egui::pos2(dlg.left() + 40.0, row_y),
        egui::vec2(dlg.width() - 70.0, 20.0),
    )
}

fn support_button_rects(dlg: egui::Rect) -> (egui::Rect, egui::Rect, egui::Rect) {
    let y = dlg.bottom() - 38.0;
    let mk = |right_offset: f32| {
        egui::Rect::from_min_size(
            egui::pos2(dlg.right() - right_offset - 88.0, y),
            egui::vec2(88.0, 26.0),
        )
    };
    (mk(208.0), mk(112.0), mk(16.0))
}

fn support_close_rect(dlg: egui::Rect) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(dlg.right() - 26.0, dlg.top() + 4.0),
        egui::vec2(20.0, 20.0),
    )
}

fn path_dialog_rect(x: f32, y: f32, w: f32, bottom: f32) -> egui::Rect {
    let dw = 560.0_f32.min((w - 40.0).max(320.0));
    let dh = 142.0;
    egui::Rect::from_min_size(
        egui::pos2(
            x + ((w - dw) / 2.0).max(8.0),
            y + ((bottom - y - dh) / 2.0).max(8.0),
        ),
        egui::vec2(dw, dh),
    )
}

fn path_dialog_input_rect(rect: egui::Rect) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(rect.left() + 12.0, rect.top() + 48.0),
        egui::vec2(rect.width() - 24.0, 22.0),
    )
}

fn path_dialog_ok_rect(rect: egui::Rect) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(rect.right() - 186.0, rect.bottom() - 30.0),
        egui::vec2(80.0, 24.0),
    )
}

fn path_dialog_cancel_rect(rect: egui::Rect) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(rect.right() - 98.0, rect.bottom() - 30.0),
        egui::vec2(88.0, 24.0),
    )
}

/// Hit rectangles of the apply-confirmation dialog. Geometry follows the
/// measured close confirmation (340x150, 69x27 buttons, Да focused yellow);
/// the two mode rows are appended between the project name and the buttons.
struct ApplyConfirmRects {
    dlg: egui::Rect,
    yes: egui::Rect,
    no: egui::Rect,
    cancel: egui::Rect,
    /// «Слить с базой» radio row.
    merge: egui::Rect,
    /// «Полная синхронизация» radio row.
    full: egui::Rect,
}

/// Top of the preview block, below the mode rows (which end at top+104).
const APPLY_PREVIEW_TOP: f32 = 110.0;
/// Line pitch of the preview text (11px font).
const APPLY_PREVIEW_LINE_H: f32 = 16.0;
/// Gap between the preview block and the button row.
const APPLY_PREVIEW_GAP: f32 = 8.0;

fn apply_confirm_rects(base: egui::Pos2, w: f32, h: f32) -> ApplyConfirmRects {
    apply_confirm_rects_for_lines(base, w, h, 0)
}

/// Apply-confirmation geometry grown downwards to fit `lines` preview text
/// lines between the mode rows and the buttons. With no lines this is exactly
/// the measured 340x150 dialog; the mode rows and button geometry keep their
/// offsets, only the bottom edge moves.
fn apply_confirm_rects_for_lines(
    base: egui::Pos2,
    w: f32,
    h: f32,
    lines: usize,
) -> ApplyConfirmRects {
    let dw = 340.0_f32;
    let extra = if lines == 0 {
        0.0
    } else {
        lines as f32 * APPLY_PREVIEW_LINE_H + APPLY_PREVIEW_GAP
    };
    let dh = 150.0_f32 + extra;
    let dx = base.x + ((w - dw) / 2.0).max(0.0);
    let dy = base.y + ((h - dh) / 2.0).max(0.0);
    let dlg = egui::Rect::from_min_size(egui::pos2(dx, dy), egui::vec2(dw, dh));
    let by = dy + dh - 40.0;
    let cancel = egui::Rect::from_min_size(egui::pos2(dlg.right() - 12.0 - 69.0, by), egui::vec2(69.0, 27.0));
    let no = egui::Rect::from_min_size(egui::pos2(cancel.left() - 8.0 - 69.0, by), egui::vec2(69.0, 27.0));
    let yes = egui::Rect::from_min_size(egui::pos2(no.left() - 8.0 - 69.0, by), egui::vec2(69.0, 27.0));
    // Rows sit below the project name (top+44) and above the preview block.
    let row_w = dw - 32.0;
    let merge = egui::Rect::from_min_size(egui::pos2(dx + 16.0, dy + 62.0), egui::vec2(row_w, 20.0));
    let full = egui::Rect::from_min_size(egui::pos2(dx + 16.0, dy + 84.0), egui::vec2(row_w, 20.0));
    ApplyConfirmRects { dlg, yes, no, cancel, merge, full }
}

/// Radio-style choice row of a measured dialog: 12px circle at the left of
/// `row`, filled dot when selected, 13px black label after it.
fn draw_radio_row(p: &egui::Painter, row: egui::Rect, label: &str, selected: bool) {
    let center = egui::pos2(row.left() + 6.0, row.center().y);
    p.circle_stroke(center, 6.0, egui::Stroke::new(1.0, BTN_BORDER_A0));
    if selected {
        p.circle_filled(center, 3.0, egui::Color32::BLACK);
    }
    text(p, row.left() + 20.0, row.top() + 2.0, label, 13.0, egui::Color32::BLACK);
}

fn object_kind_label(k: &ObjectKind) -> &'static str {
    match k {
        ObjectKind::Catalog => "Справочник",
        ObjectKind::Document => "Документ",
        ObjectKind::DocumentJournal => "Журнал документов",
        ObjectKind::BusinessProcess => "Бизнес-процесс",
        ObjectKind::Task => "Задача",
        ObjectKind::Enumeration => "Перечисление",
        ObjectKind::AccumulationRegister => "Регистр накопления",
        ObjectKind::InformationRegister => "Регистр сведений",
        ObjectKind::Report => "Отчет",
        ObjectKind::DataProcessor => "Обработка",
        ObjectKind::Constant => "Константа",
        ObjectKind::ChartOfAccounts => "План счетов",
        ObjectKind::ChartOfCharacteristicTypes => "План видов характеристик",
        ObjectKind::ChartOfCalculationTypes => "План видов расчета",
        ObjectKind::AccountingRegister => "Регистр бухгалтерии",
        ObjectKind::CalculationRegister => "Регистр расчета",
        ObjectKind::ExchangePlan => "План обмена",
        ObjectKind::FilterCriterion => "Критерий отбора",
        ObjectKind::Sequence => "Последовательность",
        ObjectKind::ExternalDataSource => "Внешний источник данных",
    }
}

fn object_kind_branch(k: &ObjectKind) -> &'static str {
    match k {
        ObjectKind::Catalog => "Справочники",
        ObjectKind::Document => "Документы",
        ObjectKind::DocumentJournal => "Журналы документов",
        ObjectKind::BusinessProcess => "Бизнес-процессы",
        ObjectKind::Task => "Задачи",
        ObjectKind::Enumeration => "Перечисления",
        ObjectKind::AccumulationRegister => "Регистры накопления",
        ObjectKind::InformationRegister => "Регистры сведений",
        ObjectKind::Report => "Отчеты",
        ObjectKind::DataProcessor => "Обработки",
        ObjectKind::Constant => "Константы",
        ObjectKind::ChartOfAccounts => "Планы счетов",
        ObjectKind::ChartOfCharacteristicTypes => "Планы видов характеристик",
        ObjectKind::ChartOfCalculationTypes => "Планы видов расчета",
        ObjectKind::AccountingRegister => "Регистры бухгалтерии",
        ObjectKind::CalculationRegister => "Регистры расчета",
        ObjectKind::ExchangePlan => "Планы обмена",
        ObjectKind::FilterCriterion => "Критерии отбора",
        ObjectKind::Sequence => "Последовательности",
        ObjectKind::ExternalDataSource => "Внешние источники данных",
    }
}

fn form_kind_label(k: FormKind) -> &'static str {
    match k {
        FormKind::List => "Форма списка",
        FormKind::Item => "Форма элемента",
        FormKind::Choice => "Форма выбора",
    }
}

fn role_label(r: AttributeRole) -> &'static str {
    match r {
        AttributeRole::Attribute => "Реквизит",
        AttributeRole::Dimension => "Измерение",
        AttributeRole::Resource => "Ресурс",
    }
}

/// 1C-style type name shown in the properties panel.
fn type_name(t: &TypeDef) -> String {
    match t {
        TypeDef::String { length } => format!("Строка({})", length),
        TypeDef::Number { length, precision } => format!("Число({},{})", length, precision),
        TypeDef::Date | TypeDef::DateOnly => "Дата".into(),
        TypeDef::Boolean => "Булево".into(),
        TypeDef::Ref { object } => format!("Ссылка: {}", object),
        TypeDef::Any => "Любой".into(),
    }
}

fn push_attribute_lines(out: &mut Vec<PLine>, a: &Attribute) {
    out.push(PLine::Section("Реквизит".into()));
    out.push(PLine::Pair("Имя".into(), a.name.clone()));
    out.push(PLine::Pair("Синоним".into(), a.synonym.clone()));
    out.push(PLine::Pair("Тип".into(), type_name(&a.ty)));
    out.push(PLine::Pair(
        "Обязательный".into(),
        if a.required { "Да" } else { "Нет" }.into(),
    ));
    out.push(PLine::Pair("Роль".into(), role_label(a.role).into()));
}

/// 1C-style type name of an editable-model type.
fn dtype_name(t: &DType) -> String {
    match t {
        DType::String => "Строка".into(),
        DType::Number { precision, scale } => format!("Число({},{})", precision, scale),
        DType::Date => "Дата".into(),
        DType::Bool => "Булево".into(),
        DType::Ref { to } => format!("Ссылка: {}", to),
        DType::Any => "Любой".into(),
    }
}

fn dform_kind_label(k: &DFormKind) -> String {
    match k {
        DFormKind::Item => "Форма элемента".into(),
        DFormKind::List => "Форма списка".into(),
        DFormKind::Choice => "Форма выбора".into(),
        DFormKind::Other(name) => name.clone(),
    }
}

fn object_ref_name(object: &ObjectRef) -> &str {
    match object {
        ObjectRef::Catalog(name) | ObjectRef::Document(name) => name,
    }
}

fn dattr<'a>(
    model: &'a ConfigModel,
    object: &ObjectRef,
    section: Option<&str>,
    name: &str,
) -> Option<&'a AttrDef> {
    let attributes = match (section, object) {
        (None, ObjectRef::Catalog(n)) => &model.catalog(n)?.attributes,
        (None, ObjectRef::Document(n)) => &model.document(n)?.attributes,
        (Some(s), ObjectRef::Catalog(n)) => {
            &model.catalog(n)?.tabular_sections.iter().find(|t| t.name == s)?.attributes
        }
        (Some(s), ObjectRef::Document(n)) => {
            &model.document(n)?.tabular_sections.iter().find(|t| t.name == s)?.attributes
        }
    };
    attributes.iter().find(|a| a.name == name)
}

fn dsection<'a>(
    model: &'a ConfigModel,
    object: &ObjectRef,
    name: &str,
) -> Option<&'a TabularDef> {
    match object {
        ObjectRef::Catalog(n) => model.catalog(n)?.tabular_sections.iter().find(|t| t.name == name),
        ObjectRef::Document(n) => model.document(n)?.tabular_sections.iter().find(|t| t.name == name),
    }
}

fn dform<'a>(
    model: &'a ConfigModel,
    object: &ObjectRef,
    name: &str,
) -> Option<&'a remove_1c::designer::model::FormDef> {
    match object {
        ObjectRef::Catalog(n) => model.catalog(n)?.forms.iter().find(|f| f.name == name),
        ObjectRef::Document(n) => model.document(n)?.forms.iter().find(|f| f.name == name),
    }
}

/// Tree icon of a form element: a matching kind icon when the atlas has one,
/// the generic element icon (`Common`) otherwise.
fn element_tree_icon(kind: &str) -> TreeIcon {
    match kind {
        "field" | "input" | "label" | "check" | "radio" => TreeIcon::Attr,
        "table" | "tablefield" => TreeIcon::Tabs,
        "group" | "page" => TreeIcon::Forms,
        "button" | "command" => TreeIcon::Commands,
        _ => TreeIcon::Common,
    }
}

/// Tree key of a form element (`<form key>:elem:<name>`).
fn form_element_tree_key(form_key: &str, element: &str) -> String {
    format!("{}:elem:{}", form_key, element)
}

/// Kind choices of the form kind selector. A kind the model does not know
/// (`Other`) is kept as the last entry so it can be restored.
fn form_kind_choices(current: &DFormKind) -> Vec<DFormKind> {
    let mut out = vec![DFormKind::Item, DFormKind::List, DFormKind::Choice];
    if let DFormKind::Other(name) = current {
        out.push(DFormKind::Other(name.clone()));
    }
    out
}

/// First free `<base><n>` name.
fn unique_name(base: &str, taken: &[String]) -> String {
    for n in 1..=9999 {
        let candidate = format!("{}{}", base, n);
        if !taken.iter().any(|t| t == &candidate) {
            return candidate;
        }
    }
    base.to_string()
}

/// Names (first column) of the rows in the object-editor section with the
/// given title; used to pick free default names for new metadata items.
fn editor_section_names(project: &Project, object: &str, tab: ObjTabId, title: &str) -> Vec<String> {
    let content = obj_editor::tab_content(project, object, tab);
    let mut out = Vec::new();
    for section in &content.sections {
        if section.title == title {
            for row in &section.rows {
                if let Some(first) = row.cells.first() {
                    out.push(first.clone());
                } else {
                    out.push(row.id.clone());
                }
            }
        }
    }
    out
}

/// Whether `row` can be removed from a tab section and produce the
/// matching action. `None` for sections without removable rows.
fn editor_row_remove_action(
    tab: ObjTabId,
    section_title: &str,
    row: &obj_editor::TabRow,
) -> Option<EditorRemoveAction> {
    if tab == ObjTabId::Forms && section_title == "Формы" && row.editable {
        return Some(EditorRemoveAction::Form(row.id.clone()));
    }
    if tab == ObjTabId::Data && row.editable {
        if section_title == "Реквизиты" {
            return Some(EditorRemoveAction::Attribute(row.id.clone()));
        }
        if section_title == "Табличные части" {
            return Some(EditorRemoveAction::TabularSection(row.id.clone()));
        }
        if let Some(rest) = section_title.strip_prefix("Реквизиты табличной части «") {
            if let Some(section) = rest.strip_suffix('»') {
                return Some(EditorRemoveAction::TabularAttribute(
                    section.to_string(),
                    row.id.rsplit('.').next().unwrap_or(&row.id).to_string(),
                ));
            }
        }
        if section_title == "Измерения" {
            return Some(EditorRemoveAction::Dimension(row.id.clone()));
        }
        if section_title == "Ресурсы" {
            return Some(EditorRemoveAction::Resource(row.id.clone()));
        }
    }
    None
}

const ED_BG: egui::Color32 = egui::Color32::from_rgb(0xFC, 0xFA, 0xEB);
const ED_BORDER: egui::Color32 = egui::Color32::from_rgb(0xB3, 0xAC, 0x86);
const ED_TAB: egui::Color32 = egui::Color32::from_rgb(0xEB, 0xE6, 0xCC);
const ED_TAB_LINE: egui::Color32 = egui::Color32::from_rgb(0xCC, 0xC6, 0xAD);
const ED_TITLE: egui::Color32 = egui::Color32::from_rgb(0xCC, 0xCC, 0xCC);
const ED_DARK: egui::Color32 = egui::Color32::from_rgb(0x73, 0x73, 0x73);
const ED_SEL: egui::Color32 = egui::Color32::from_rgb(0x53, 0x6A, 0xC2);

/// Position/size of the object-editor child window inside the workspace.
fn object_editor_window_rect(
    work: egui::Rect,
    maximized: bool,
    pos: Option<(f32, f32)>,
    size: Option<(f32, f32)>,
) -> egui::Rect {
    let avail = work.shrink(6.0);
    if maximized {
        return avail;
    }
    let def_w = 612.0f32.min(avail.width().max(1.0));
    let def_h = 625.0f32.min(avail.height().max(1.0));
    let (w, h) = match size {
        Some((w, h)) => (
            w.clamp(520.0f32.min(avail.width().max(1.0)), avail.width().max(1.0)),
            h.clamp(430.0f32.min(avail.height().max(1.0)), avail.height().max(1.0)),
        ),
        None => (def_w, def_h),
    };
    let (px, py) = pos.unwrap_or((0.0, 0.0));
    let x = avail.left() + px.clamp(0.0, (avail.width() - w).max(0.0));
    let y = avail.top() + py.clamp(0.0, (avail.height() - h).max(0.0));
    egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h))
}

/// 1C olive-glass button used in the object editor (pressed/disabled states).
fn draw_ed_button(
    p: &egui::Painter,
    r: egui::Rect,
    label: &str,
    enabled: bool,
    pressed: bool,
    with_arrow: bool,
    pointer: Option<egui::Pos2>,
) {
    let hovered = enabled && pointer.map(|pt| r.contains(pt)).unwrap_or(false);
    let (top, mid, bot, border) = if !enabled {
        (
            egui::Color32::from_rgb(0xFA, 0xF8, 0xEE),
            egui::Color32::from_rgb(0xF6, 0xF3, 0xE4),
            egui::Color32::from_rgb(0xF2, 0xEF, 0xDF),
            egui::Color32::from_rgb(0xDB, 0xD7, 0xBE),
        )
    } else if pressed || hovered {
        (
            egui::Color32::from_rgb(0xEC, 0xE8, 0xD2),
            egui::Color32::from_rgb(0xE6, 0xE1, 0xC8),
            egui::Color32::from_rgb(0xDF, 0xD9, 0xBE),
            egui::Color32::from_rgb(0xB0, 0xA8, 0x82),
        )
    } else {
        (
            egui::Color32::from_rgb(0xFE, 0xFD, 0xFC),
            egui::Color32::from_rgb(0xF4, 0xF1, 0xDC),
            egui::Color32::from_rgb(0xEA, 0xE6, 0xCE),
            egui::Color32::from_rgb(0xBC, 0xB5, 0x92),
        )
    };
    let h = r.height();
    p.rect_filled(
        egui::Rect::from_min_size(egui::pos2(r.left() + 1.0, r.top()), egui::vec2(r.width() - 2.0, h * 0.5)),
        0.0,
        top,
    );
    p.rect_filled(
        egui::Rect::from_min_size(egui::pos2(r.left(), r.top() + h * 0.5), egui::vec2(r.width(), h * 0.25)),
        0.0,
        mid,
    );
    p.rect_filled(
        egui::Rect::from_min_size(egui::pos2(r.left() + 1.0, r.top() + h * 0.75), egui::vec2(r.width() - 2.0, h * 0.25)),
        0.0,
        bot,
    );
    p.rect_stroke(r, 3.0, egui::Stroke::new(1.0, border), egui::StrokeKind::Inside);
    let color = if enabled {
        egui::Color32::BLACK
    } else {
        egui::Color32::from_rgb(0x9A, 0x97, 0x88)
    };
    if with_arrow {
        let lr = egui::Rect::from_min_max(r.min, egui::pos2(r.right() - 18.0, r.bottom()));
        p.text(
            lr.center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(13.0),
            color,
        );
        p.text(
            egui::pos2(r.right() - 12.0, r.center().y),
            egui::Align2::CENTER_CENTER,
            "▾",
            egui::FontId::proportional(10.0),
            color,
        );
    } else {
        p.text(
            r.center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(13.0),
            color,
        );
    }
}

/// Small 14x14 metadata-object icon in the editor title bar.
fn draw_ed_object_icon(p: &egui::Painter, x: f32, y: f32, kind: &ObjectKind) {
    let r = egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(14.0, 14.0));
    p.rect_filled(r, 1.0, egui::Color32::WHITE);
    p.rect_stroke(
        r,
        1.0,
        egui::Stroke::new(1.0, egui::Color32::from_rgb(0x7A, 0x7A, 0x7A)),
        egui::StrokeKind::Inside,
    );
    let head = match kind {
        ObjectKind::Catalog => egui::Color32::from_rgb(0x4A, 0x7E, 0xB5),
        ObjectKind::Document => egui::Color32::from_rgb(0x5A, 0x9A, 0x5A),
        _ => egui::Color32::from_rgb(0x8A, 0x7A, 0x4A),
    };
    p.rect_filled(
        egui::Rect::from_min_size(egui::pos2(x + 2.0, y + 2.0), egui::vec2(10.0, 3.0)),
        0.0,
        head,
    );
    for dx in [4.0f32, 7.0, 10.0] {
        p.line_segment(
            [egui::pos2(x + dx, y + 7.5), egui::pos2(x + dx, y + 12.0)],
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0x9A, 0x9A, 0x9A)),
        );
    }
}

/// One text-editing operation decoded from the frame's input events.
enum EdKeyOp {
    Text(String),
    Paste(String),
    Backspace,
    Delete,
    Left(bool),
    Right(bool),
    Home(bool),
    End(bool),
    SelectAll,
    Copy,
    Cut,
    Newline,
}

/// Selected character range `(start, end)` for the caret/anchor pair.
fn ed_selection(caret: usize, anchor: Option<usize>) -> Option<(usize, usize)> {
    anchor.and_then(|a| {
        if a == caret {
            None
        } else {
            Some((a.min(caret), a.max(caret)))
        }
    })
}

/// Replace the selection (if any) with `s` at the caret, then move the caret
/// past the inserted text. This is the core of real in-place 1C editing:
/// characters appear where the caret is, not always at the end.
fn ed_insert(chars: &mut Vec<char>, caret: &mut usize, anchor: &mut Option<usize>, s: &str) {
    if let Some((a, b)) = ed_selection(*caret, *anchor) {
        chars.drain(a..b);
        *caret = a;
    }
    for ch in s.chars() {
        chars.insert(*caret, ch);
        *caret += 1;
    }
    *anchor = None;
}

/// Delete the selected range. Returns false when there was no selection.
fn ed_delete_selection(chars: &mut Vec<char>, caret: &mut usize, anchor: &mut Option<usize>) -> bool {
    if let Some((a, b)) = ed_selection(*caret, *anchor) {
        chars.drain(a..b);
        *caret = a;
        *anchor = None;
        true
    } else {
        false
    }
}

/// Character index of the caret nearest to `rel_x` inside a single-line text
/// layout (used when clicking inside an already focused field).
fn ed_caret_at(ctx: &egui::Context, text: &str, rel_x: f32) -> usize {
    let font = egui::FontId::proportional(13.0);
    let galley = ctx.fonts_mut(|f| f.layout_no_wrap(text.to_string(), font, egui::Color32::BLACK));
    usize::from(galley.cursor_from_pos(egui::vec2(rel_x, 8.0)).index)
}

/// Paint an editable single-line field's text with a real caret, selection
/// highlight limited to the selected characters, horizontal scrolling and
/// clipping to the input box.
fn draw_ed_text_line(
    p: &egui::Painter,
    inner: egui::Rect,
    text: &str,
    focused: bool,
    caret: usize,
    anchor: Option<usize>,
    scroll_x: &mut f32,
) {
    let font = egui::FontId::proportional(13.0);
    let galley = p.layout_no_wrap(text.to_string(), font.clone(), egui::Color32::BLACK);
    let text_w = galley.size().x;
    let len = text.chars().count();
    let caret = caret.min(len);
    let sel = ed_selection(caret, anchor);
    let caret_x = galley
        .pos_from_cursor(egui::text::CCursor::new(caret))
        .left();
    let inner_w = inner.width();
    let max_scroll = (text_w + 6.0 - inner_w).max(0.0);
    if focused {
        if caret_x - *scroll_x > inner_w - 8.0 {
            *scroll_x = (caret_x - inner_w + 14.0).min(max_scroll);
        }
        if caret_x < *scroll_x + 2.0 {
            *scroll_x = (caret_x - 2.0).max(0.0);
        }
    } else {
        *scroll_x = 0.0;
    }
    let sx = scroll_x.clamp(0.0, max_scroll);
    let cp = p.with_clip_rect(inner);
    let ox = inner.left() + 2.0 - sx;
    let oy = inner.top() + 2.5;
    let x_at = |idx: usize| -> f32 {
        if idx == 0 {
            ox
        } else if idx >= len {
            ox + text_w
        } else {
            ox + galley
                .pos_from_cursor(egui::text::CCursor::new(idx))
                .left()
        }
    };
    let sel_rect = sel.and_then(|(a, b)| {
        let (ax, bx) = (x_at(a), x_at(b));
        let r = egui::Rect::from_min_max(
            egui::pos2(ax, inner.top() + 1.0),
            egui::pos2(bx.max(ax + 1.0), inner.bottom() - 1.0),
        )
        .intersect(inner);
        (r.width() > 0.0).then_some(r)
    });
    if let Some(hr) = sel_rect {
        cp.rect_filled(hr, 0.0, ED_SEL);
    }
    cp.galley(egui::pos2(ox, oy), galley.clone(), egui::Color32::BLACK);
    if let Some(hr) = sel_rect {
        let wg = p.layout_no_wrap(text.to_string(), font, egui::Color32::WHITE);
        p.with_clip_rect(hr).galley(egui::pos2(ox, oy), wg, egui::Color32::WHITE);
    }
    if focused && sel.is_none() {
        let cx = x_at(caret) + 0.5;
        if cx >= inner.left() - 1.0 && cx <= inner.right() + 1.0 {
            cp.line_segment(
                [egui::pos2(cx, inner.top() + 1.0), egui::pos2(cx, inner.bottom() - 1.0)],
                egui::Stroke::new(1.0, egui::Color32::BLACK),
            );
        }
    }
}

/// Shorten `text` to fit `max_w` pixels at the 13px UI font, appending «…».
fn fit_text_ellipsis(p: &egui::Painter, text: &str, max_w: f32) -> String {
    if max_w <= 4.0 || text.is_empty() {
        return String::new();
    }
    let font = egui::FontId::proportional(13.0);
    let full_w = p
        .layout_no_wrap(text.to_string(), font.clone(), egui::Color32::BLACK)
        .size()
        .x;
    if full_w <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let mut s: String = chars[..mid].iter().collect();
        s.push('…');
        let w = p
            .layout_no_wrap(s, font.clone(), egui::Color32::BLACK)
            .size()
            .x;
        if w <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 {
        return "…".to_string();
    }
    let mut s: String = chars[..lo].iter().collect();
    s.push('…');
    s
}

/// Resize edge/corner under the pointer inside the outer `edge` pixels.
fn resize_dir_at(
    rect: egui::Rect,
    pos: egui::Pos2,
    edge: f32,
) -> Option<egui::ResizeDirection> {
    use egui::ResizeDirection as RD;
    let (dl, dr, dt, db) = (
        pos.x - rect.left(),
        rect.right() - pos.x,
        pos.y - rect.top(),
        rect.bottom() - pos.y,
    );
    if dl < 0.0 || dr < 0.0 || dt < 0.0 || db < 0.0 {
        return None;
    }
    if dl <= edge && dt <= edge {
        Some(RD::NorthWest)
    } else if dr <= edge && dt <= edge {
        Some(RD::NorthEast)
    } else if dl <= edge && db <= edge {
        Some(RD::SouthWest)
    } else if dr <= edge && db <= edge {
        Some(RD::SouthEast)
    } else if dl <= edge {
        Some(RD::West)
    } else if dr <= edge {
        Some(RD::East)
    } else if dt <= edge {
        Some(RD::North)
    } else if db <= edge {
        Some(RD::South)
    } else {
        None
    }
}

fn resize_cursor(dir: egui::ResizeDirection) -> egui::CursorIcon {
    use egui::ResizeDirection as RD;
    match dir {
        RD::North | RD::South => egui::CursorIcon::ResizeVertical,
        RD::East | RD::West => egui::CursorIcon::ResizeHorizontal,
        RD::NorthWest | RD::SouthEast => egui::CursorIcon::ResizeNwSe,
        RD::NorthEast | RD::SouthWest => egui::CursorIcon::ResizeNeSw,
    }
}

// ---- creating and deleting metadata objects ---------------------------------
/// Metadata object kinds the configuration tree can create.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum NewObjectKind {
    Catalog,
    Document,
    AccumulationRegister,
    InformationRegister,
}

impl NewObjectKind {
    /// Menu order of the create commands (the tree's branch order).
    const ALL: [NewObjectKind; 4] = [
        NewObjectKind::Catalog,
        NewObjectKind::Document,
        NewObjectKind::AccumulationRegister,
        NewObjectKind::InformationRegister,
    ];

    fn object_kind(self) -> ObjectKind {
        match self {
            NewObjectKind::Catalog => ObjectKind::Catalog,
            NewObjectKind::Document => ObjectKind::Document,
            NewObjectKind::AccumulationRegister => ObjectKind::AccumulationRegister,
            NewObjectKind::InformationRegister => ObjectKind::InformationRegister,
        }
    }

    /// 1C-style default name prefix of a new object (`Справочник1`, ...).
    fn base_name(self) -> &'static str {
        match self {
            NewObjectKind::Catalog => "Справочник",
            NewObjectKind::Document => "Документ",
            NewObjectKind::AccumulationRegister => "РегистрНакопления",
            NewObjectKind::InformationRegister => "РегистрСведений",
        }
    }

    fn menu_label(self) -> &'static str {
        match self {
            NewObjectKind::Catalog => "Добавить справочник",
            NewObjectKind::Document => "Добавить документ",
            NewObjectKind::AccumulationRegister => "Добавить регистр накопления",
            NewObjectKind::InformationRegister => "Добавить регистр сведений",
        }
    }

    fn branch(self) -> &'static str {
        object_kind_branch(&self.object_kind())
    }

    /// Names already used by this kind in the model: a default name must not
    /// collide with them.
    fn taken_names(self, model: &ConfigModel) -> Vec<String> {
        match self {
            NewObjectKind::Catalog => model.catalogs.iter().map(|c| c.name.clone()).collect(),
            NewObjectKind::Document => model.documents.iter().map(|d| d.name.clone()).collect(),
            NewObjectKind::AccumulationRegister => model
                .accumulation_registers
                .iter()
                .map(|r| r.name.clone())
                .collect(),
            NewObjectKind::InformationRegister => model
                .information_registers
                .iter()
                .map(|r| r.name.clone())
                .collect(),
        }
    }
}

/// Add a new object of `kind`; the name doubles as synonym, like the default
/// 1C does for a freshly created metadata object.
fn add_object(model: &mut ConfigModel, kind: NewObjectKind, name: &str) -> Result<(), ModelError> {
    match kind {
        NewObjectKind::Catalog => model.add_catalog(name, name),
        NewObjectKind::Document => model.add_document(name, name),
        NewObjectKind::AccumulationRegister => {
            model.add_accumulation_register(name, name, AccKind::Balances)
        }
        NewObjectKind::InformationRegister => model.add_information_register(name, name, false),
    }
}

/// Remove an object (with all its attributes, tabular sections and forms).
fn remove_object(
    model: &mut ConfigModel,
    kind: &ObjectKind,
    name: &str,
) -> Result<(), ModelError> {
    match kind {
        ObjectKind::Catalog => model.remove_catalog(name),
        ObjectKind::Document => model.remove_document(name),
        ObjectKind::AccumulationRegister => model.remove_accumulation_register(name),
        ObjectKind::InformationRegister => model.remove_information_register(name),
        // Kinds the editable model does not hold cannot be removed here.
        _ => Err(ModelError::NotFound {
            kind: "object",
            name: name.to_string(),
        }),
    }
}

/// Tree key of a newly created object and the expansion keys that reveal it
/// (root, its branch and the object itself).
fn created_object_keys(kind: NewObjectKind, name: &str) -> (String, Vec<String>) {
    let key = format!("obj:{}", name);
    (
        key.clone(),
        vec!["root".to_string(), format!("folder:{}", kind.branch()), key],
    )
}

/// Question of the delete confirmation.
fn delete_object_prompt(kind: &ObjectKind, name: &str) -> String {
    format!("Удалить {} {}?", object_kind_label(kind).to_lowercase(), name)
}

/// Metadata object addressed by a tree key, when the key is the object row
/// itself (child rows have their own delete buttons).
fn selected_object(model: &ConfigModel, key: &str) -> Option<(ObjectKind, String)> {
    let name = key.strip_prefix("obj:")?;
    if name.contains(':') {
        return None;
    }
    if model.catalog(name).is_some() {
        Some((ObjectKind::Catalog, name.to_string()))
    } else if model.document(name).is_some() {
        Some((ObjectKind::Document, name.to_string()))
    } else if model.accumulation_register(name).is_some() {
        Some((ObjectKind::AccumulationRegister, name.to_string()))
    } else if model.information_register(name).is_some() {
        Some((ObjectKind::InformationRegister, name.to_string()))
    } else {
        None
    }
}

fn support_state_hint(state: u8) -> &'static str {
    match state {
        1 => "Объект поставщика редактируется с сохранением поддержки",
        2 => "Объект поставщика снят с поддержки",
        _ => "Объект поставщика не редактируется",
    }
}

/// Commands of the configurator menu bar and toolbar. Every command has a
/// real implementation in [`App::run_bar_action`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BarAction {
    New,
    Open,
    Save,
    Cut,
    Copy,
    Paste,
    Print,
    PrintPreview,
    Undo,
    Redo,
    Find,
    FindNext,
    FindPrev,
    Windows,
    Person,
    Help,
    DocList,
    Info,
    ExportConfig,
    ApplyConfig,
    LaunchEnterprise,
    CheckConfig,
    QueryCtor,
    Messages,
    Debugger,
    LoadExtensions,
    OpenConfig,
    CloseConfig,
    SupportSettings,
    StorageSettings,
}

/// Toolbar icon hit rectangles in content coordinates and their commands.
const TOOLBAR_HITS: &[(f32, f32, f32, f32, BarAction)] = &[
    (7.0, 46.0, 25.0, 25.0, BarAction::New),
    (29.0, 46.0, 25.0, 25.0, BarAction::Open),
    (51.0, 46.0, 25.0, 25.0, BarAction::Save),
    (81.0, 46.0, 25.0, 25.0, BarAction::Cut),
    (102.0, 46.0, 25.0, 25.0, BarAction::Copy),
    (125.0, 46.0, 25.0, 24.0, BarAction::Paste),
    (154.0, 46.0, 25.0, 25.0, BarAction::Print),
    (176.0, 46.0, 25.0, 25.0, BarAction::PrintPreview),
    (208.0, 48.0, 22.0, 22.0, BarAction::Undo),
    (229.0, 48.0, 22.0, 22.0, BarAction::Redo),
    (255.0, 46.0, 25.0, 25.0, BarAction::Find),
    (279.0, 46.0, 25.0, 25.0, BarAction::FindNext),
    (452.0, 46.0, 25.0, 25.0, BarAction::FindPrev),
    (475.0, 46.0, 25.0, 25.0, BarAction::FindNext),
    (504.0, 46.0, 25.0, 25.0, BarAction::Windows),
    (531.0, 46.0, 25.0, 25.0, BarAction::Person),
    (554.0, 46.0, 25.0, 25.0, BarAction::Help),
    (577.0, 46.0, 25.0, 25.0, BarAction::DocList),
    (600.0, 46.0, 25.0, 25.0, BarAction::Info),
    (7.0, 72.0, 25.0, 25.0, BarAction::OpenConfig),
    (30.0, 72.0, 25.0, 25.0, BarAction::ExportConfig),
    (56.0, 72.0, 25.0, 25.0, BarAction::ApplyConfig),
    (80.0, 72.0, 25.0, 25.0, BarAction::CheckConfig),
    (107.0, 72.0, 25.0, 25.0, BarAction::LaunchEnterprise),
];

fn bar_action_hint(action: BarAction) -> &'static str {
    match action {
        BarAction::New => "Ctrl+N",
        BarAction::Open => "Ctrl+O",
        BarAction::Save => "Ctrl+S",
        BarAction::Cut => "Ctrl+X",
        BarAction::Copy => "Ctrl+C",
        BarAction::Paste => "Ctrl+V",
        BarAction::Undo => "Ctrl+Z",
        BarAction::Redo => "Ctrl+Y",
        BarAction::Find => "Ctrl+F",
        BarAction::FindNext => "",
        BarAction::FindPrev => "",
        BarAction::LaunchEnterprise => "F5",
        BarAction::QueryCtor => "F2",
        BarAction::Debugger => "F3",
        BarAction::Messages => "F4",
        BarAction::Help => "F1",
        BarAction::StorageSettings => settings_window::SHORTCUT_HINT,
        _ => "",
    }
}

/// Dropdown rows of a menu-bar title (index into `designer_skin::MENU_ITEMS`,
/// 1..=7; index 0 «Файл» has its own menu). `None` action = separator.
fn bar_menu_rows(idx: usize) -> Vec<(&'static str, Option<BarAction>)> {
    match idx {
        1 => vec![
            ("Отменить", Some(BarAction::Undo)),
            ("Повторить", Some(BarAction::Redo)),
            ("", None),
            ("Вырезать", Some(BarAction::Cut)),
            ("Копировать", Some(BarAction::Copy)),
            ("Вставить", Some(BarAction::Paste)),
            ("", None),
            ("Найти", Some(BarAction::Find)),
            ("Найти следующий", Some(BarAction::FindNext)),
        ],
        2 => vec![
            ("Открыть конфигурацию", Some(BarAction::OpenConfig)),
            ("Закрыть конфигурацию", Some(BarAction::CloseConfig)),
            ("", None),
            ("Сохранить конфигурацию", Some(BarAction::Save)),
            ("Применить конфигурацию...", Some(BarAction::ApplyConfig)),
            ("Проверить конфигурацию", Some(BarAction::CheckConfig)),
            ("Загрузить расширения форм", Some(BarAction::LoadExtensions)),
            ("", None),
            ("Поддержка — настройка поддержки...", Some(BarAction::SupportSettings)),
            ("", None),
            ("1С:Предприятие", Some(BarAction::LaunchEnterprise)),
        ],
        3 => vec![
            ("Запустить 1С:Предприятие", Some(BarAction::LaunchEnterprise)),
            ("Отладчик", Some(BarAction::Debugger)),
            ("Сообщения", Some(BarAction::Messages)),
            ("Конструктор запросов", Some(BarAction::QueryCtor)),
        ],
        4 => vec![
            ("Применить конфигурацию к базе...", Some(BarAction::ApplyConfig)),
            ("Проверить конфигурацию", Some(BarAction::CheckConfig)),
            ("Загрузить расширения форм", Some(BarAction::LoadExtensions)),
            ("", None),
            (settings_window::MENU_LABEL, Some(BarAction::StorageSettings)),
        ],
        5 => vec![
            ("Конструктор запросов", Some(BarAction::QueryCtor)),
            ("Проверить конфигурацию", Some(BarAction::CheckConfig)),
            ("Печать дерева конфигурации", Some(BarAction::Print)),
            ("Выгрузить конфигурацию в файл", Some(BarAction::ExportConfig)),
            ("", None),
            ("Справка", Some(BarAction::Help)),
        ],
        6 => vec![
            ("Отладчик", Some(BarAction::Debugger)),
            ("Сообщения", Some(BarAction::Messages)),
            ("Конструктор запросов", Some(BarAction::QueryCtor)),
        ],
        7 => vec![
            ("Справка по конфигуратору", Some(BarAction::Help)),
            ("О программе", Some(BarAction::Info)),
        ],
        _ => Vec::new(),
    }
}

fn bar_menu_width(idx: usize) -> f32 {
    let x = designer_skin::MENU_ITEMS[idx].1;
    if idx + 1 < designer_skin::MENU_ITEMS.len() {
        (designer_skin::MENU_ITEMS[idx + 1].1 - x + 10.0).max(90.0).min(280.0)
    } else {
        220.0
    }
}

fn bar_menu_rect(idx: usize, x: f32, y: f32) -> egui::Rect {
    let rows = bar_menu_rows(idx);
    let h: f32 = rows
        .iter()
        .map(|(_, a)| if a.is_some() { MENU_ROW_H } else { MENU_SEP_H })
        .sum();
    let w = match idx {
        1 | 2 | 5 => 250.0,
        4 => 330.0,
        _ => 230.0,
    };
    let _ = bar_menu_width(idx);
    egui::Rect::from_min_size(
        egui::pos2(x + designer_skin::MENU_ITEMS[idx].1 - 8.0, y + 45.0),
        egui::vec2(w, h + 4.0),
    )
}

fn bar_menu_action_at(idx: usize, pos: egui::Pos2, rect: egui::Rect) -> Option<BarAction> {
    if !rect.contains(pos) {
        return None;
    }
    let mut top = rect.top() + 2.0;
    for (_, action) in bar_menu_rows(idx) {
        let h = if action.is_some() { MENU_ROW_H } else { MENU_SEP_H };
        let row = egui::Rect::from_min_size(egui::pos2(rect.left(), top), egui::vec2(rect.width(), h));
        if row.contains(pos) {
            return action;
        }
        top += h;
    }
    None
}

fn toolbar_action_at(pos: egui::Pos2, x: f32, y: f32) -> Option<BarAction> {
    // toolbar search/lookup combo
    let combo = egui::Rect::from_min_size(egui::pos2(x + 305.0, y + 49.0), egui::vec2(150.0, 19.0));
    if combo.contains(pos) {
        return Some(BarAction::Find);
    }
    for &(dx, dy, dw, dh, action) in TOOLBAR_HITS {
        let r = egui::Rect::from_min_size(egui::pos2(x + dx, y + dy), egui::vec2(dw, dh));
        if r.contains(pos) {
            return Some(action);
        }
    }
    None
}

fn menu_title_at(pos: egui::Pos2, x: f32, y: f32) -> Option<usize> {
    for i in 0..designer_skin::MENU_ITEMS.len() {
        let start = designer_skin::MENU_ITEMS[i].1 - 7.0;
        let end = if i + 1 < designer_skin::MENU_ITEMS.len() {
            designer_skin::MENU_ITEMS[i + 1].1 - 7.0
        } else {
            start + 58.0
        };
        let r = egui::Rect::from_min_size(egui::pos2(x + start, y + 23.0), egui::vec2(end - start, 22.0));
        if r.contains(pos) {
            return Some(i);
        }
    }
    None
}

/// Command of the «Действия» menu.
#[derive(Clone, PartialEq, Eq, Debug)]
enum DesignerAction {
    Add(NewObjectKind),
    Delete,
    LoadFormExtensions,
}

enum DesignerMenuRow {
    Sep,
    Action(DesignerAction, &'static str, bool),
}

/// Rows of the «Действия» menu of the configuration tree. `can_delete` is
/// false unless an object row is selected.
fn designer_action_rows(can_delete: bool) -> Vec<DesignerMenuRow> {
    let mut rows: Vec<DesignerMenuRow> = NewObjectKind::ALL
        .iter()
        .map(|k| DesignerMenuRow::Action(DesignerAction::Add(*k), k.menu_label(), true))
        .collect();
    rows.push(DesignerMenuRow::Sep);
    rows.push(DesignerMenuRow::Action(
        DesignerAction::Delete,
        "Удалить объект",
        can_delete,
    ));
    rows.push(DesignerMenuRow::Action(
        DesignerAction::LoadFormExtensions,
        "Загрузить расширения форм",
        true,
    ));
    rows
}

fn designer_menu_height(rows: &[DesignerMenuRow]) -> f32 {
    rows.iter()
        .map(|row| match row {
            DesignerMenuRow::Sep => MENU_SEP_H,
            DesignerMenuRow::Action(..) => MENU_ROW_H,
        })
        .sum()
}

const DESIGNER_ACTIONS_MENU_W: f32 = 240.0;

/// Clickable «Действия» label (with its dropdown arrow) in the panel band.
fn designer_actions_btn_rect(x: f32, y: f32) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(x, y + designer_skin::ACTIONS_Y),
        egui::vec2(64.0, designer_skin::ACTIONS_H),
    )
}

/// Clickable "+" button of the panel band (opens the same create menu).
fn designer_actions_add_rect(x: f32, y: f32) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(x + 66.0, y + designer_skin::ACTIONS_Y),
        egui::vec2(24.0, designer_skin::ACTIONS_H),
    )
}

fn designer_actions_menu_rect(x: f32, y: f32) -> egui::Rect {
    let rows = designer_action_rows(false);
    egui::Rect::from_min_size(
        egui::pos2(
            x + 4.0,
            y + designer_skin::ACTIONS_Y + designer_skin::ACTIONS_H,
        ),
        egui::vec2(DESIGNER_ACTIONS_MENU_W, designer_menu_height(&rows) + 4.0),
    )
}

/// Height of one properties row (module editors take several lines).
fn pline_height(line: &PLine) -> f32 {
    match line {
        PLine::Module { .. } => 92.0,
        PLine::Buttons(_) => 24.0,
        _ => TREE_ROW_H,
    }
}

/// Single-line property input with an end caret while focused.
fn draw_prop_input(p: &egui::Painter, r: egui::Rect, value: &str, focused: bool) {
    p.rect_filled(r, 0.0, egui::Color32::WHITE);
    p.rect_stroke(
        r,
        0.0,
        egui::Stroke::new(1.0, if focused { FOCUS_YELLOW } else { BTN_BORDER_A0 }),
        egui::StrokeKind::Inside,
    );
    let cp = p.with_clip_rect(r.shrink(2.0));
    text(&cp, r.left() + 3.0, r.top() + 2.0, value, 13.0, egui::Color32::BLACK);
    if focused {
        let galley = cp.layout_no_wrap(
            value.to_string(),
            egui::FontId::proportional(13.0),
            egui::Color32::BLACK,
        );
        let cx = (r.left() + 3.0 + galley.size().x).min(r.right() - 3.0);
        cp.line_segment(
            [egui::pos2(cx, r.top() + 3.0), egui::pos2(cx, r.bottom() - 3.0)],
            egui::Stroke::new(1.0, egui::Color32::BLACK),
        );
    }
}

/// Multi-line module editor: shows the tail of the source that fits, with a
/// caret after the last line while focused.
fn draw_prop_module(p: &egui::Painter, r: egui::Rect, source: &str, focused: bool) {
    p.rect_filled(r, 0.0, egui::Color32::WHITE);
    p.rect_stroke(
        r,
        0.0,
        egui::Stroke::new(1.0, if focused { FOCUS_YELLOW } else { BTN_BORDER_A0 }),
        egui::StrokeKind::Inside,
    );
    let cp = p.with_clip_rect(r.shrink(3.0));
    let line_h = 14.0;
    let max_lines = (((r.height() - 6.0) / line_h).floor() as usize).max(1);
    let lines: Vec<&str> = source.split('\n').collect();
    let start = lines.len().saturating_sub(max_lines);
    for (i, line) in lines[start..].iter().enumerate() {
        text(
            &cp,
            r.left() + 4.0,
            r.top() + 4.0 + i as f32 * line_h,
            line,
            12.0,
            egui::Color32::BLACK,
        );
    }
    if focused {
        let last = lines.last().copied().unwrap_or("");
        let galley = cp.layout_no_wrap(
            last.to_string(),
            egui::FontId::proportional(12.0),
            egui::Color32::BLACK,
        );
        let y = r.top() + 4.0 + (lines.len() - start).saturating_sub(1) as f32 * line_h;
        let cx = (r.left() + 4.0 + galley.size().x).min(r.right() - 4.0);
        cp.line_segment(
            [egui::pos2(cx, y), egui::pos2(cx, y + line_h)],
            egui::Stroke::new(1.0, egui::Color32::BLACK),
        );
    }
}

// One metadata object and its children (attributes, tabular sections, forms).
/// Rows of «Общие → Подсистемы»: top-level subsystems and their nested
/// children (metadata class 21) with real names decoded from the base.
fn push_subsystem_rows(
    rows: &mut Vec<DRow>,
    cfg: &Configuration,
    level: u8,
    ex: &HashSet<String>,
    query: &str,
) {
    fn rec(
        rows: &mut Vec<DRow>,
        cfg: &Configuration,
        guid: &str,
        level: u8,
        ex: &HashSet<String>,
        query: &str,
        searching: bool,
    ) {
        let Some(sub) = cfg
            .subsystem_defs
            .iter()
            .find(|s| s.guid.eq_ignore_ascii_case(guid))
        else {
            return;
        };
        if searching
            && !sub.name.to_lowercase().contains(query)
            && !sub.synonym.to_lowercase().contains(query)
        {
            return;
        }
        let key = format!("subsys:{}", sub.guid);
        let expanded = ex.contains(&key);
        rows.push(DRow {
            key: key.clone(),
            label: sub.name.clone(),
            level,
            icon: TreeIcon::Common,
            expandable: !sub.children.is_empty(),
            expanded,
        });
        if !expanded {
            return;
        }
        if !sub.child_guids.is_empty() {
            for cg in &sub.child_guids {
                if let Some(child) = cfg
                    .subsystem_defs
                    .iter()
                    .find(|s| s.guid.eq_ignore_ascii_case(cg))
                {
                    rec(rows, cfg, &child.guid, level + 1, ex, query, searching);
                }
            }
        } else {
            for child_name in &sub.children {
                if let Some(child) = cfg.subsystem_defs.iter().find(|s| {
                    &s.name == child_name && s.parent.as_deref() == Some(sub.name.as_str())
                }) {
                    rec(rows, cfg, &child.guid, level + 1, ex, query, searching);
                }
            }
        }
    }
    let searching = !query.is_empty();
    for top in cfg.subsystem_defs.iter().filter(|s| s.parent.is_none()) {
        rec(rows, cfg, &top.guid, level, ex, query, searching);
    }
}

struct SubCheckRow {
    guid: String,
    label: String,
    level: u8,
    has_children: bool,
    expanded: bool,
    checked: bool,
}

/// Flattened subsystem checklist for the object editor «Подсистемы» tab:
/// top-level subsystems with nested children, checked when the subsystem
/// content contains the edited object.
fn collect_sub_check_rows(
    cfg: &Configuration,
    object: &str,
    expanded: &HashSet<String>,
) -> Vec<SubCheckRow> {
    fn rec(
        out: &mut Vec<SubCheckRow>,
        cfg: &Configuration,
        sub: &remove_1c::meta::Subsystem,
        level: u8,
        object: &str,
        expanded: &HashSet<String>,
    ) {
        let key = sub.guid.to_ascii_lowercase();
        let is_expanded = expanded.contains(&key);
        out.push(SubCheckRow {
            guid: key.clone(),
            label: sub.name.clone(),
            level,
            has_children: !sub.children.is_empty(),
            expanded: is_expanded,
            checked: sub.content.iter().any(|r| r.name == object),
        });
        if is_expanded {
            let mut children: Vec<&remove_1c::meta::Subsystem> = Vec::new();
            if !sub.child_guids.is_empty() {
                for cg in &sub.child_guids {
                    if let Some(child) = cfg
                        .subsystem_defs
                        .iter()
                        .find(|s| s.guid.eq_ignore_ascii_case(cg))
                    {
                        children.push(child);
                    }
                }
            } else {
                for child_name in &sub.children {
                    if let Some(child) = cfg.subsystem_defs.iter().find(|s| {
                        &s.name == child_name && s.parent.as_deref() == Some(sub.name.as_str())
                    }) {
                        children.push(child);
                    }
                }
            }
            for child in children {
                rec(out, cfg, child, level + 1, object, expanded);
            }
        }
    }
    let mut out = Vec::new();
    for top in cfg.subsystem_defs.iter().filter(|s| s.parent.is_none()) {
        rec(&mut out, cfg, top, 0, object, expanded);
    }
    out
}

fn push_object_rows(
    rows: &mut Vec<DRow>,
    obj: &MetadataObject,
    level: u8,
    ex: &HashSet<String>,
    model: Option<&ConfigModel>,
) {
    let key = format!("obj:{}", obj.name);
    let expandable = !(obj.attributes.is_empty() && obj.tabular_sections.is_empty() && obj.forms.is_empty());
    let expanded = ex.contains(&key);
    rows.push(DRow {
        key: key.clone(),
        label: obj.name.clone(),
        level,
        icon: TreeIcon::for_object(&obj.kind),
        expandable,
        expanded,
    });
    if !expanded {
        return;
    }
    let child = level + 1;
    if !obj.attributes.is_empty() {
        let gkey = format!("{}:attrs", key);
        rows.push(DRow {
            key: gkey.clone(),
            label: "Реквизиты".into(),
            level: child,
            icon: TreeIcon::Attr,
            expandable: true,
            expanded: ex.contains(&gkey),
        });
        if ex.contains(&gkey) {
            for a in &obj.attributes {
                rows.push(DRow {
                    key: format!("{}:attr:{}", key, a.name),
                    label: a.name.clone(),
                    level: child + 1,
                    icon: TreeIcon::Attr,
                    expandable: false,
                    expanded: false,
                });
            }
        }
    }
    if !obj.tabular_sections.is_empty() {
        let gkey = format!("{}:tabs", key);
        rows.push(DRow {
            key: gkey.clone(),
            label: "Табличные части".into(),
            level: child,
            icon: TreeIcon::Tabs,
            expandable: true,
            expanded: ex.contains(&gkey),
        });
        if ex.contains(&gkey) {
            for ts in &obj.tabular_sections {
                let tkey = format!("{}:tab:{}", key, ts.name);
                rows.push(DRow {
                    key: tkey.clone(),
                    label: ts.name.clone(),
                    level: child + 1,
                    icon: TreeIcon::Tabs,
                    expandable: !ts.attributes.is_empty(),
                    expanded: ex.contains(&tkey),
                });
                if ex.contains(&tkey) {
                    for a in &ts.attributes {
                        rows.push(DRow {
                            key: format!("{}:attr:{}", tkey, a.name),
                            label: a.name.clone(),
                            level: child + 2,
                            icon: TreeIcon::Attr,
                            expandable: false,
                            expanded: false,
                        });
                    }
                }
            }
        }
    }
    if !obj.forms.is_empty() {
        let gkey = format!("{}:forms", key);
        rows.push(DRow {
            key: gkey.clone(),
            label: "Формы".into(),
            level: child,
            icon: TreeIcon::Forms,
            expandable: true,
            expanded: ex.contains(&gkey),
        });
        if ex.contains(&gkey) {
            for f in &obj.forms {
                let fkey = format!("{}:form:{}", key, f.name);
                // Elements live in the editable project model, not in the
                // session configuration (meta::FormMeta keeps only name/kind).
                let elements = model
                    .and_then(|m| {
                        let object = match obj.kind {
                            ObjectKind::Catalog => Some(ObjectRef::catalog(&obj.name)),
                            ObjectKind::Document => Some(ObjectRef::document(&obj.name)),
                            _ => None,
                        };
                        object.and_then(|o| dform(m, &o, &f.name))
                    })
                    .map(|f| f.elements.as_slice())
                    .unwrap_or(&[]);
                let fexpanded = ex.contains(&fkey);
                rows.push(DRow {
                    key: fkey.clone(),
                    label: f.name.clone(),
                    level: child + 1,
                    icon: TreeIcon::Forms,
                    expandable: !elements.is_empty(),
                    expanded: fexpanded,
                });
                if fexpanded {
                    for element in elements {
                        rows.push(DRow {
                            key: form_element_tree_key(&fkey, &element.name),
                            label: element.name.clone(),
                            level: child + 2,
                            icon: element_tree_icon(&element.kind),
                            expandable: false,
                            expanded: false,
                        });
                    }
                }
            }
        }
    }
}

// Configurator object-editor pages (measured live, agent-a VM fnd_16)
const CATALOG_PAGES: &[&str] = &[
    "Основные", "Подсистемы", "Функциональные опции", "Иерархия", "Владельцы",
    "Данные", "Нумерация", "Формы", "Поле ввода", "Команды", "Макеты",
    "Ввод на основании", "Права", "Обмен данными", "Прочее",
];
const DOC_PAGES: &[&str] = &[
    "Основные", "Подсистемы", "Функциональные опции", "Данные", "Нумерация",
    "Движения", "Последовательности", "Журналы", "Формы", "Поле ввода",
    "Команды", "Макеты", "Ввод на основании", "Права", "Обмен данными", "Прочее",
];
// Основные single-line fields: (label, rel y offset from editor top)
const EDITOR_FIELDS: &[(&str, f32)] = &[
    ("Имя", 38.0),
    ("Синоним", 60.0),
    ("Комментарий", 82.0),
    ("Представление объекта", 126.0),
    ("Расширенное представление объекта", 168.0),
    ("Представление списка", 210.0),
    ("Расширенное представление списка", 252.0),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Icon {
    None,
    Plus,
    Copy,
    Edit,
    Flag,
    Delete,
    Refresh,
    Period,
    Post,
    Unpost,
    Search,
    SearchAdv,
    Cancel,
    Link,
    Settings,
    List,
    Form,
    Help,
    MoveUp,
    MoveDown,
    SortUp,
    SortDown,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MAct {
    None,
    Create,
    CopyDoc,
    EditDoc,
    ToggleMark,
    DeleteDoc,
    RefreshList,
    Add,
    PostClose,
    Write,
    Post,
    Unpost,
    CopyLink,
    Find,
    RefreshItem,
    ShowInList,
    CopyRow,
    DeleteRow,
    MoveRowUp,
    MoveRowDown,
    Help,
    SaveCopy,
    PrintList,
    PrintTable,
}

#[derive(Clone, Copy)]
struct MEntry {
    label: &'static str,
    hint: &'static str,
    icon: Icon,
    disabled: bool,
    submenu: bool,
    action: MAct,
    sep: bool,
}

const fn mi(label: &'static str, hint: &'static str, icon: Icon, action: MAct) -> MEntry {
    MEntry { label, hint, icon, disabled: false, submenu: false, action, sep: false }
}
const fn mid(label: &'static str, hint: &'static str, icon: Icon) -> MEntry {
    MEntry { label, hint, icon, disabled: true, submenu: false, action: MAct::None, sep: false }
}
const fn msep() -> MEntry {
    MEntry { label: "", hint: "", icon: Icon::None, disabled: false, submenu: false, action: MAct::None, sep: true }
}

static DOCLIST_MENU: &[MEntry] = &[
    mi("Создать", "Ins", Icon::Plus, MAct::Create),
    mi("Скопировать", "F9", Icon::Copy, MAct::CopyDoc),
    mi("Изменить", "F2", Icon::Edit, MAct::EditDoc),
    mi("Пометить на удаление / Снять пометку", "Del", Icon::Flag, MAct::ToggleMark),
    mi("Удалить", "Shift+Del", Icon::Delete, MAct::DeleteDoc),
    mi("Обновить", "F5", Icon::Refresh, MAct::RefreshList),
    msep(),
    mid("Установить период…", "", Icon::Period),
    msep(),
    mi("Провести", "", Icon::Post, MAct::Post),
    mi("Отменить проведение", "", Icon::Unpost, MAct::Unpost),
    msep(),
    mi("Найти", "Ctrl+F", Icon::Search, MAct::Find),
    mid("Расширенный поиск", "Alt+F", Icon::SearchAdv),
    mid("Отменить поиск", "Ctrl+Q", Icon::Cancel),
    mi("Получить ссылку…", "", Icon::Link, MAct::CopyLink),
    msep(),
    mid("Настроить список…", "", Icon::Settings),
    mid("Выбрать настройки…", "", Icon::Settings),
    mid("Сохранить настройки…", "", Icon::Settings),
    mid("Установить стандартные настройки", "", Icon::None),
    msep(),
    mi("Вывести список…", "", Icon::List, MAct::PrintList),
    mid("Управление поиском", "", Icon::Search),
    mid("Изменить форму…", "", Icon::Form),
    mi("Справка", "F1", Icon::Help, MAct::Help),
    mi("Сохранить базу в копию...", "", Icon::Settings, MAct::SaveCopy),
];

static DOCITEM_MENU: &[MEntry] = &[
    mi("Провести и закрыть", "", Icon::Post, MAct::PostClose),
    mi("Записать", "Ctrl+S", Icon::Edit, MAct::Write),
    mi("Перечитать", "", Icon::Refresh, MAct::RefreshItem),
    mi("Скопировать", "", Icon::Copy, MAct::CopyDoc),
    mi("Пометить на удаление / Снять пометку", "", Icon::Flag, MAct::ToggleMark),
    mi("Удалить", "", Icon::Delete, MAct::DeleteDoc),
    msep(),
    mi("Провести", "", Icon::Post, MAct::Post),
    mi("Отменить проведение", "", Icon::Unpost, MAct::Unpost),
    msep(),
    mi("Показать в списке", "", Icon::List, MAct::ShowInList),
    mi("Вывести список…", "", Icon::List, MAct::PrintList),
    mid("Изменить форму…", "", Icon::Form),
    mi("Справка", "F1", Icon::Help, MAct::Help),
];

static TABULAR_MENU: &[MEntry] = &[
    mi("Добавить", "Ins", Icon::Plus, MAct::Add),
    mi("Скопировать", "F9", Icon::Copy, MAct::CopyRow),
    mid("Изменить", "F2", Icon::Edit),
    mi("Удалить", "Del", Icon::Delete, MAct::DeleteRow),
    mid("Закончить редактирование", "Shift+F2", Icon::Edit),
    mid("Найти: N - 1", "Ctrl+Alt+F", Icon::None),
    mid("Расширенный поиск", "Alt+F", Icon::SearchAdv),
    mid("Отменить поиск", "Ctrl+Q", Icon::Cancel),
    msep(),
    mi("Переместить вверх", "Ctrl+Shift+Up", Icon::MoveUp, MAct::MoveRowUp),
    mi("Переместить вниз", "Ctrl+Shift+Down", Icon::MoveDown, MAct::MoveRowDown),
    msep(),
    mid("Сортировать по возрастанию", "", Icon::SortUp),
    mid("Сортировать по убыванию", "", Icon::SortDown),
    mi("Вывести список…", "", Icon::List, MAct::PrintTable),
];

static CATALOG_MENU: &[MEntry] = &[
    mi("Создать", "Ins", Icon::Plus, MAct::Create),
    mi("Скопировать", "F9", Icon::Copy, MAct::CopyDoc),
    mi("Изменить", "F2", Icon::Edit, MAct::EditDoc),
    mi("Пометить на удаление / Снять пометку", "Del", Icon::Flag, MAct::ToggleMark),
    mi("Удалить", "Shift+Del", Icon::Delete, MAct::DeleteDoc),
    mi("Обновить", "F5", Icon::Refresh, MAct::RefreshList),
    msep(),
    mi("Найти", "Ctrl+F", Icon::Search, MAct::Find),
    mi("Получить ссылку…", "", Icon::Link, MAct::CopyLink),
    msep(),
    mi("Вывести список…", "", Icon::List, MAct::PrintList),
    msep(),
    mi("Справка", "F1", Icon::Help, MAct::Help),
];

fn menu_entries(kind: u8) -> &'static [MEntry] {
    match kind {
        0 => DOCLIST_MENU,
        1 => DOCITEM_MENU,
        3 => CATALOG_MENU,
        _ => TABULAR_MENU,
    }
}

fn menu_width(kind: u8) -> f32 {
    match kind {
        0 => 390.0,
        1 => 340.0,
        3 => 330.0,
        _ => 347.0,
    }
}

fn menu_content_h(entries: &[MEntry]) -> f32 {
    entries
        .iter()
        .map(|e| if e.sep { MENU_SEP_H } else { MENU_ROW_H })
        .sum()
}

/// Target path for the GUI "save base to a copy" action: `REMOVE1C_SAVE_TO`
/// when set, otherwise a fixed file in the temp directory.
fn save_copy_target() -> String {
    std::env::var("REMOVE1C_SAVE_TO")
        .ok()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| {
            std::env::temp_dir()
                .join("remove1c-save-copy.1CD")
                .to_string_lossy()
                .into_owned()
        })
}

/// Save the session base into `target` and build the toast lines
/// (first line black, second line blue).
fn save_copy_notice(session: &Session, target: &str) -> (String, String) {
    match session.save_to(target) {
        Ok(()) => ("База сохранена в копию:".to_string(), target.to_string()),
        Err(e) => ("Не удалось сохранить базу:".to_string(), e),
    }
}

// Anchor of the "Еще" button that owns the menu (same geometry as the button
// drawn in the command bars): right edge at window right - 20, h26.
fn more_button_rect(kind: u8, base: egui::Pos2, w: f32) -> egui::Rect {
    let top = base.y + CONTENT_Y;
    let by = match kind {
        0 => top + 52.0,
        1 => top + 44.0,
        _ => top + 148.0,
    };
    egui::Rect::from_min_size(egui::pos2(base.x + w - 80.0, by), egui::vec2(60.0, 26.0))
}

fn menu_rect(kind: u8, base: egui::Pos2, w: f32, h: f32, content_h: f32) -> egui::Rect {
    let b = more_button_rect(kind, base, w);
    let top = b.bottom() + 1.0;
    // Right-aligned to the command bar's right edge (= window right, as live).
    let right = base.x + w;
    let width = menu_width(kind);
    let bottom = if kind == 1 {
        // docItem: height fits content (fully visible)
        top + content_h + 4.0
    } else {
        // docList / tabular: fixed window height, content scrolls inside
        (base.y + h).max(top + 4.0)
    };
    egui::Rect::from_min_max(egui::pos2(right - width, top), egui::pos2(right, bottom))
}

// ---- Calendar helpers for the Дата popup (no chrono dependency) -------------
const MONTH_FULL: [&str; 12] = [
    "Январь", "Февраль", "Март", "Апрель", "Май", "Июнь",
    "Июль", "Август", "Сентябрь", "Октябрь", "Ноябрь", "Декабрь",
];
const MONTH_SHORT: [&str; 12] = [
    "Янв", "Фев", "Мар", "Апр", "Май", "Июн",
    "Июл", "Авг", "Сен", "Окт", "Ноя", "Дек",
];

fn days_in_month(y: i32, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 { 29 } else { 28 }
        }
        _ => 30,
    }
}

// Days since 1970-01-01 (Howard Hinnant's civil-calendar arithmetic).
fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = y as i64 - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = if m > 2 { m - 3 } else { m + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + d as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe as i64 - 719468
}

fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    ((y + if m <= 2 { 1 } else { 0 }) as i32, m, d)
}

// Monday-first weekday index (0=Пн … 6=Вс).
fn weekday_mon0(y: i32, m: u32, d: u32) -> u32 {
    ((days_from_civil(y, m, d) + 3).rem_euclid(7)) as u32
}

fn today_ymd() -> (i32, u32, u32) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    civil_from_days((secs / 86400) as i64)
}

// Leading DD.MM.YYYY of a 1C date value like "15.12.2026 13:19:13".
fn date_parts(s: &str) -> Option<(i32, u32, u32)> {
    let head = s.split_whitespace().next()?;
    let mut it = head.split('.');
    let d: u32 = it.next()?.parse().ok()?;
    let m: u32 = it.next()?.parse().ok()?;
    let y: i32 = it.next()?.parse().ok()?;
    if (1..=31).contains(&d) && (1..=12).contains(&m) {
        Some((y, m, d))
    } else {
        None
    }
}

fn fmt_date_1c(y: i32, m: u32, d: u32) -> String {
    format!("{:02}.{:02}.{} 0:00:00", d, m, y)
}

// Popup rect: 361x249 at (x+76, content top+154).
fn calendar_rect(base: egui::Pos2) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(base.x + 76.0, base.y + CONTENT_Y + 154.0),
        egui::vec2(361.0, 249.0),
    )
}

// Year dropdown (measured live by VM agent-a): 109x238 border box, vertically
// centered on the 31px year header cell, so it extends 103px above the popup.
fn year_list_rect(cal: egui::Rect) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(cal.left(), cal.top() + 15.5 - 119.0),
        egui::vec2(109.0, 238.0),
    )
}

// 16x16 placeholder icons drawn with painter primitives (no bitmaps available).
fn menu_icon(p: &egui::Painter, r: egui::Rect, icon: Icon, col: egui::Color32) {
    let st = egui::Stroke::new(1.4, col);
    let c = r.center();
    let l = r.left();
    let t = r.top();
    match icon {
        Icon::None => {}
        Icon::Plus => {
            p.line_segment([egui::pos2(c.x - 5.0, c.y), egui::pos2(c.x + 5.0, c.y)], st);
            p.line_segment([egui::pos2(c.x, c.y - 5.0), egui::pos2(c.x, c.y + 5.0)], st);
        }
        Icon::Copy => {
            let a = egui::Rect::from_min_size(egui::pos2(l + 2.0, t + 2.0), egui::vec2(8.0, 9.0));
            let b = egui::Rect::from_min_size(egui::pos2(l + 5.0, t + 5.0), egui::vec2(8.0, 9.0));
            p.rect_stroke(a, 0.0, st, egui::StrokeKind::Inside);
            p.rect_stroke(b, 0.0, st, egui::StrokeKind::Inside);
        }
        Icon::Edit => {
            p.line_segment([egui::pos2(l + 3.0, r.bottom() - 3.0), egui::pos2(r.right() - 4.0, t + 4.0)], st);
            p.line_segment([egui::pos2(l + 3.0, r.bottom() - 3.0), egui::pos2(l + 7.0, r.bottom() - 4.0)], st);
            p.line_segment([egui::pos2(l + 3.0, r.bottom() - 3.0), egui::pos2(l + 4.0, r.bottom() - 7.0)], st);
        }
        Icon::Flag => {
            p.line_segment([egui::pos2(l + 4.0, t + 2.0), egui::pos2(l + 4.0, r.bottom() - 2.0)], st);
            p.line_segment([egui::pos2(l + 4.0, t + 3.0), egui::pos2(r.right() - 3.0, t + 5.0)], st);
            p.line_segment([egui::pos2(r.right() - 3.0, t + 5.0), egui::pos2(l + 4.0, t + 8.0)], st);
        }
        Icon::Delete => {
            p.line_segment([egui::pos2(l + 4.0, t + 4.0), egui::pos2(r.right() - 4.0, r.bottom() - 4.0)], st);
            p.line_segment([egui::pos2(r.right() - 4.0, t + 4.0), egui::pos2(l + 4.0, r.bottom() - 4.0)], st);
        }
        Icon::Refresh => {
            p.circle_stroke(c, 5.0, st);
            p.line_segment([egui::pos2(c.x + 2.0, c.y - 6.0), egui::pos2(c.x + 6.0, c.y - 4.0)], st);
            p.line_segment([egui::pos2(c.x + 6.0, c.y - 4.0), egui::pos2(c.x + 3.0, c.y - 1.5)], st);
        }
        Icon::Period => {
            let cal = egui::Rect::from_min_size(egui::pos2(l + 3.0, t + 3.0), egui::vec2(10.0, 10.0));
            p.rect_stroke(cal, 0.0, st, egui::StrokeKind::Inside);
            p.line_segment([egui::pos2(cal.left(), cal.top() + 3.0), egui::pos2(cal.right(), cal.top() + 3.0)], st);
            p.circle_filled(egui::pos2(cal.center().x, cal.center().y + 2.0), 1.6, col);
        }
        Icon::Post => {
            p.line_segment([egui::pos2(l + 3.0, c.y), egui::pos2(c.x - 1.0, r.bottom() - 4.0)], st);
            p.line_segment([egui::pos2(c.x - 1.0, r.bottom() - 4.0), egui::pos2(r.right() - 3.0, t + 4.0)], st);
        }
        Icon::Unpost => {
            p.line_segment([egui::pos2(l + 3.0, c.y), egui::pos2(c.x - 1.0, r.bottom() - 4.0)], st);
            p.line_segment([egui::pos2(c.x - 1.0, r.bottom() - 4.0), egui::pos2(r.right() - 3.0, t + 4.0)], st);
            p.line_segment([egui::pos2(r.right() - 3.0, r.bottom() - 3.0), egui::pos2(l + 3.0, t + 3.0)], st);
        }
        Icon::Search | Icon::SearchAdv => {
            let cc = egui::pos2(c.x - 2.0, c.y - 2.0);
            p.circle_stroke(cc, 4.0, st);
            p.line_segment([egui::pos2(cc.x + 3.0, cc.y + 3.0), egui::pos2(cc.x + 7.0, cc.y + 7.0)], st);
            if icon == Icon::SearchAdv {
                p.line_segment([egui::pos2(l + 2.0, r.bottom() - 3.0), egui::pos2(l + 7.0, r.bottom() - 3.0)], st);
            }
        }
        Icon::Cancel => {
            p.circle_stroke(c, 5.0, st);
            p.line_segment([egui::pos2(c.x - 3.0, c.y - 3.0), egui::pos2(c.x + 3.0, c.y + 3.0)], st);
        }
        Icon::Link => {
            p.circle_stroke(egui::pos2(c.x - 3.0, c.y - 3.0), 3.0, st);
            p.circle_stroke(egui::pos2(c.x + 3.0, c.y + 3.0), 3.0, st);
            p.line_segment([egui::pos2(c.x - 1.0, c.y - 1.0), egui::pos2(c.x + 1.0, c.y + 1.0)], st);
        }
        Icon::Settings => {
            p.circle_stroke(c, 3.0, st);
            for (dx, dy) in [(0.0, -1.0), (0.0, 1.0), (-1.0, 0.0), (1.0, 0.0)] {
                p.line_segment(
                    [egui::pos2(c.x + dx * 4.0, c.y + dy * 4.0), egui::pos2(c.x + dx * 6.5, c.y + dy * 6.5)],
                    st,
                );
            }
        }
        Icon::List => {
            for i in 0..3 {
                let yy = t + 4.0 + i as f32 * 4.0;
                p.rect_filled(egui::Rect::from_min_size(egui::pos2(l + 3.0, yy), egui::vec2(2.0, 2.0)), 0.0, col);
                p.line_segment([egui::pos2(l + 7.0, yy + 1.0), egui::pos2(r.right() - 3.0, yy + 1.0)], st);
            }
        }
        Icon::Form => {
            let fr = egui::Rect::from_min_size(egui::pos2(l + 3.0, t + 2.0), egui::vec2(10.0, 12.0));
            p.rect_stroke(fr, 0.0, st, egui::StrokeKind::Inside);
            p.line_segment([egui::pos2(fr.left() + 2.0, fr.top() + 4.0), egui::pos2(fr.right() - 2.0, fr.top() + 4.0)], st);
            p.line_segment([egui::pos2(fr.left() + 2.0, fr.top() + 7.0), egui::pos2(fr.right() - 4.0, fr.top() + 7.0)], st);
        }
        Icon::Help => {
            p.circle_stroke(c, 6.0, st);
            p.text(c, egui::Align2::CENTER_CENTER, "?", egui::FontId::proportional(10.0), col);
        }
        Icon::MoveUp | Icon::SortUp => {
            p.line_segment([egui::pos2(c.x, r.bottom() - 3.0), egui::pos2(c.x, t + 3.0)], st);
            p.line_segment([egui::pos2(c.x, t + 3.0), egui::pos2(c.x - 3.0, t + 6.0)], st);
            p.line_segment([egui::pos2(c.x, t + 3.0), egui::pos2(c.x + 3.0, t + 6.0)], st);
            if icon == Icon::SortUp {
                p.line_segment([egui::pos2(l + 2.0, r.bottom() - 3.0), egui::pos2(l + 5.0, r.bottom() - 3.0)], st);
            }
        }
        Icon::MoveDown | Icon::SortDown => {
            p.line_segment([egui::pos2(c.x, t + 3.0), egui::pos2(c.x, r.bottom() - 3.0)], st);
            p.line_segment([egui::pos2(c.x, r.bottom() - 3.0), egui::pos2(c.x - 3.0, r.bottom() - 6.0)], st);
            p.line_segment([egui::pos2(c.x, r.bottom() - 3.0), egui::pos2(c.x + 3.0, r.bottom() - 6.0)], st);
            if icon == Icon::SortDown {
                p.line_segment([egui::pos2(l + 2.0, t + 3.0), egui::pos2(l + 5.0, t + 3.0)], st);
            }
        }
    }
}

/// One group of links on the «Главное» page. Returns the y below the group.
fn draw_home_group(
    p: &egui::Painter,
    x0: f32,
    y0: f32,
    w: f32,
    title: &str,
    items: &[&EnterpriseCommand],
    links: &mut Vec<(egui::Rect, EnterpriseCommand)>,
    max_rows: usize,
) -> f32 {
    if items.is_empty() {
        return y0;
    }
    let mut y = y0;
    text(p, x0, y, title, 16.0, egui::Color32::from_rgb(0x1A, 0x1A, 0x1A));
    y += 24.0;
    p.line_segment(
        [egui::pos2(x0, y - 4.0), egui::pos2(x0 + w, y - 4.0)],
        egui::Stroke::new(1.0, egui::Color32::from_rgb(0xD8, 0xD8, 0xD8)),
    );
    let link_color = egui::Color32::from_rgb(0x1A, 0x64, 0xC8);
    for cmd in items.iter().take(max_rows) {
        let r = egui::Rect::from_min_size(egui::pos2(x0, y), egui::vec2(w, 24.0));
        text(p, x0 + 4.0, y + 3.0, "›", 14.0, link_color);
        text(p, x0 + 20.0, y + 3.0, &cmd.title, 14.0, link_color);
        links.push((r, (*cmd).clone()));
        y += 26.0;
    }
    if items.len() > max_rows {
        text(
            p,
            x0 + 20.0,
            y,
            &format!("... и ещё {}", items.len() - max_rows),
            12.0,
            egui::Color32::from_gray(0x80),
        );
        y += 22.0;
    }
    y + 12.0
}

struct App {
    session: Session,
    doc_sel: usize,
    line_sel: i32,
    last_click: f64,
    last_row: i32,
    // cell editing (docItem)
    focus_col: usize, // 1=Номенклатура 2=Цена 3=Количество 4=Скидка 5=Сумма
    editing: bool,
    edit_buf: String,
    picker_open: bool,
    picker_sel: usize,
    nom_highlight: bool,
    maximized: bool,
    field_focus: u8, // 0=none 1=Номер 2=Дата 3=Наименование (catalog item form)
    field_buf: String,
    cat_sel: usize,
    pickall_open: bool,
    pickall_sel: usize,
    del_confirm: bool,
    doc_dirty: bool,
    close_confirm: bool,
    toast_lines: Option<(String, String, f64)>,
    mode_designer: bool,
    designer_sel: String,
    designer_expanded: HashSet<String>,
    designer_scroll: f32,
    /// Cached configurator tree rows (rebuilt only when search, expansion or
    /// the configuration model changes): building rows every frame stalled
    /// the UI on real accounting configurations.
    tree_cache: std::rc::Rc<Vec<DRow>>,
    tree_cache_sig: u64,
    tree_cache_query: String,
    designer_props: Option<String>,
    props_scroll: f32,
    designer_last_key: String,
    /// Inline property field being edited: (tree node key, field).
    designer_focus: Option<(String, PropField)>,
    /// Text buffer of the focused property field.
    designer_edit: String,
    /// Tree node whose attribute type dropdown is open.
    designer_type_menu: Option<String>,
    /// Properties node whose form-kind dropdown is open.
    designer_kind_menu: Option<String>,
    /// Inline warning of the last edit: (tree node key, message).
    designer_warning: Option<(String, String)>,
    /// «Действия» menu of the configuration tree is open.
    designer_actions_menu: bool,
    /// Object pending deletion confirmation: (kind, name).
    designer_delete: Option<(ObjectKind, String)>,
    // Configurator project (lazily built from the session configuration)
    project: Option<Project>,
    recent: RecentProjects,
    recent_loaded: bool,
    file_menu_open: bool,
    path_dialog: Option<PathDialog>,
    /// «Применить конфигурацию базы данных» confirmation is showing.
    apply_confirm: bool,
    /// Mode chosen in that confirmation (merge or full synchronization).
    apply_mode: ApplyMode,
    /// Preview of the apply (summary, destructive warning or error).
    apply_preview: ApplyPreview,
    /// First Да click of a destructive apply was given: the dialog now asks
    /// for the second, explicit confirmation.
    apply_destructive_confirm: bool,
    project_notice: Option<(String, f64)>,
    last_window_title: String,
    editor_open: bool,
    editor_object: String,
    editor_page: usize,
    /// Object-editor field being edited: focus, buffer and original value.
    editor_focus: Option<EditorFocus>,
    editor_edit: String,
    editor_orig: String,
    /// Caret position (character index) and selection anchor inside the
    /// focused field (`None` = no selection, typing inserts at the caret).
    editor_caret: usize,
    editor_sel_anchor: Option<usize>,
    /// Horizontal scroll of a focused single-line field, keeping the caret in view.
    editor_scroll_x: f32,
    /// Floating child-window geometry (relative to the workspace top-left).
    editor_pos: Option<(f32, f32)>,
    editor_size: Option<(f32, f32)>,
    editor_maximized: bool,
    editor_drag: Option<egui::Vec2>,
    editor_resize: Option<(egui::ResizeDirection, (f32, f32), egui::Vec2, egui::Pos2)>,
    editor_scroll: f32,
    /// Selected table row on a tab: (section index, row index).
    editor_sel: Option<(usize, usize)>,
    editor_actions_menu: bool,
    /// Expanded subsystems in the object editor «Подсистемы» checklist.
    editor_sub_expanded: HashSet<String>,
    /// Object-module editor window (real egui TextEdit in the light 1C skin).
    module_window_open: bool,
    module_object: String,
    module_title: String,
    module_buf: String,
    module_orig: String,
    module_error: Option<String>,
    // "Еще" dropdown menus: 0=docList command bar, 1=docItem command bar,
    // 2=tabular-part toolbar. Only one can be open at a time (modal overlay).
    menu: Option<u8>,
    menu_scroll: f32,
    menu_hover: Option<usize>,
    // date-picker calendar popup (docItem Дата field)
    calendar_open: bool,
    cal_year: i32,
    cal_month: u32,
    cal_year_list: bool,
    cal_month_focus: bool,
    // search/filter fields: docList command bar and docItem tabular toolbar
    doc_search: String,
    doc_search_focus: bool,
    doc_filter_menu: bool,
    tab_search: String,
    tab_search_focus: bool,
    /// Status of a base-copy save (shown as a toast on the next frame).
    save_notice: Option<(String, String)>,
    /// Commands of the enterprise interface, built from the running config.
    enterprise_commands: Vec<EnterpriseCommand>,
    /// Data-driven enterprise shell (login, section panel, section pages) for
    /// real configurations with subsystem metadata; `None` keeps the legacy
    /// enterprise shell (demo/modeled bases).
    enterprise_shell: Option<enterprise_shell::EntShell>,
    /// True while the shell frame is being painted (its state is temporarily
    /// taken out of `enterprise_shell` for that frame).
    enterprise_shell_drawing: bool,
    /// Open read-only register list (None when a catalog/document form shows).
    register_list: Option<RegisterListForm>,
    /// Attribute edited in the generic item screen (field_focus == 3).
    generic_field: Option<String>,
    /// First visible row of each interactive group table (key: lowercase
    /// tabular section name). Absent means row 0.
    group_table_scroll: BTreeMap<String, usize>,
    /// Query constructor window (F2): state and edit buffers.
    query_window_open: bool,
    query_ctor: QueryConstructor,
    query_from_input: String,
    query_field_input: String,
    query_condition_input: String,
    query_order_input: String,
    query_join_kind: JoinKind,
    query_join_table_input: String,
    query_join_on_input: String,
    query_group_input: String,
    query_having_input: String,
    query_output: String,
    query_error: String,
    /// Debugger window (F3): module source, breakpoints, active session.
    debug_window_open: bool,
    debug_source: String,
    debug_breakpoints: String,
    debug_session: Option<DebugSession>,
    debug_paused: bool,
    debug_status: String,
    debug_locals: String,
    debug_result: String,
    /// Messages panel (F4) showing the event log.
    messages_window_open: bool,
    /// `Сообщить(...)` output of the last finished debug module run.
    module_messages: Vec<String>,
    /// Background session load in progress (loading screen shown).
    loading: Option<AppLoad>,
    /// Error of the last background load (error screen shown).
    load_error: Option<String>,
    /// Raw base path the session is loaded from (REMOVE1C_BASE / launcher).
    source_path: Option<String>,
    /// File where enterprise-mode data changes are persisted.
    data_snapshot_path: Option<PathBuf>,
    /// File where the enterprise shell's per-user favorites/history persist.
    enterprise_state_path: Option<PathBuf>,
    /// Scroll offset (pixels) of the open enterprise list/table.
    list_scroll: f32,
    /// Catalog list «фильтр» toggle: show only items marked for deletion.
    catalog_filter_marked: bool,
    /// Open dropdown of the configurator menu bar (index 1..=7).
    designer_menu: Option<usize>,
    /// Configuration editor panel is open (initial state is closed, as in 1C;
    /// the toolbar «Открыть конфигурацию» button opens it).
    config_open: bool,
    /// Width of the left configuration panel, draggable by its splitter.
    config_panel_w: f32,
    /// Internal panel splitter drag anchor (cursor x offset at drag start).
    panel_resize_anchor: Option<f32>,
    /// Supplier support state: 0 = not editable, 1 = editable with support
    /// preservation, 2 = removed from support.
    support_state: u8,
    /// Radio selections of the two support-rule groups in the dialog:
    /// [«Изменения разрешены», «Изменения не рекомендуются»].
    support_choice: [u8; 2],
    support_dialog_open: bool,
    /// Show «Обновление сведений о поддержке...» in the status bar until then.
    support_recalc_until: f64,
    /// Search query of the configurator toolbar/tree search fields.
    designer_search: String,
    designer_search_focus: bool,
    /// Internal clipboard for Cut/Copy/Paste in property fields.
    designer_clipboard: String,
    /// Help and About windows of the configurator.
    designer_help: bool,
    designer_about: bool,
    /// Undo/redo history of the project model.
    undo_stack: Vec<ConfigModel>,
    redo_stack: Vec<ConfigModel>,
    /// Bumped whenever `enterprise_commands` is rebuilt (invalidates the
    /// cached command-band layout).
    enterprise_commands_rev: u64,
    /// Configuration signature the cached `enterprise_commands` was built for.
    enterprise_commands_sig: u64,
    /// Cached visible links of the enterprise command band.
    command_band_cache: view_cache::CommandBandCache,
    /// Cached columns/widths/table names of the open list screen.
    list_layout_cache: view_cache::ListLayoutCache,
    /// Cached «только помеченные» index filter of the catalog list.
    marked_filter_cache: view_cache::MarkedFilterCache,
    /// Cached display data of the open generic item form.
    item_view_cache: Option<std::rc::Rc<enterprise::ItemViewCache>>,
    /// Cached start-page blocks of the enterprise shell.
    ent_home_cache: view_cache::KeyedCache<u64, Vec<enterprise_shell::EntPageBlock>>,
    /// Cached object information page of the enterprise shell.
    ent_page_cache: view_cache::KeyedCache<String, enterprise_shell::EntPageCache>,
    /// Cached title-bar search results of the enterprise shell.
    ent_search_cache: view_cache::KeyedCache<(u64, usize, String), Vec<enterprise_shell::EntSearchResult>>,
    /// Incremented when the shell (sections) is rebuilt; part of search cache key.
    ent_sections_epoch: u64,
    /// Cached `TabContent` of the open designer object editor tab.
    editor_tab_cache: view_cache::KeyedCache<designer_object_editor::TabCacheKey, obj_editor::TabContent>,
    /// Bumped after project edits/undo/redo; part of the editor tab cache key.
    project_revision: u64,
}

impl Default for App {
    fn default() -> Self {
        // Data source: optional REMOVE1C_BASE=1CD/.dt/dir path loads a real base
        // on a background thread and does not seed; otherwise demo Session,
        // seeded only when REMOVE1C_SEED is set.
        let designer_mode =
            std::env::var("REMOVE1C_MODE").ok().as_deref() == Some("designer");
        let base_path = std::env::var("REMOVE1C_BASE")
            .ok()
            .or_else(|| std::env::var("REMOVE1C_DT").ok())
            .filter(|p| !p.trim().is_empty());
        let mut app = App::blank();
        app.mode_designer = designer_mode;
        match base_path {
            Some(p) => app.start_loading(p, designer_mode),
            None => app.initialize(Session::new(), designer_mode, None),
        }
        app
    }
}


fn apply_1c_visuals(ctx: &egui::Context) {
    let mut v = egui::Visuals::light();
    v.window_fill = egui::Color32::from_rgb(0xFC, 0xFA, 0xEB);
    v.panel_fill = egui::Color32::from_rgb(0xFC, 0xFA, 0xEB);
    v.faint_bg_color = egui::Color32::from_rgb(0xF1, 0xEE, 0xDA);
    v.extreme_bg_color = egui::Color32::WHITE;
    v.window_stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(0x80, 0x80, 0x80));
    v.window_corner_radius = egui::CornerRadius::same(0);
    v.widgets.noninteractive.bg_stroke =
        egui::Stroke::new(1.0, egui::Color32::from_rgb(0xBC, 0xB5, 0x92));
    v.widgets.inactive.bg_fill = egui::Color32::from_rgb(0xF4, 0xF1, 0xDC);
    v.widgets.inactive.weak_bg_fill = egui::Color32::from_rgb(0xF4, 0xF1, 0xDC);
    v.widgets.hovered.bg_fill = egui::Color32::from_rgb(0xE6, 0xE1, 0xC8);
    v.widgets.hovered.weak_bg_fill = egui::Color32::from_rgb(0xE6, 0xE1, 0xC8);
    v.widgets.active.bg_fill = egui::Color32::from_rgb(0xDF, 0xD9, 0xBE);
    v.selection.bg_fill = egui::Color32::from_rgb(0x53, 0x6A, 0xC2);
    v.selection.stroke = egui::Stroke::new(1.0, egui::Color32::WHITE);
    ctx.set_theme(egui::ThemePreference::Light);
    ctx.set_visuals(v);
    ctx.all_styles_mut(|style| {
        style
            .text_styles
            .insert(egui::TextStyle::Body, egui::FontId::proportional(13.0));
        style
            .text_styles
            .insert(egui::TextStyle::Button, egui::FontId::proportional(13.0));
        style
            .text_styles
            .insert(egui::TextStyle::Monospace, egui::FontId::monospace(13.0));
    });
}

fn register_arial(cc: &eframe::CreationContext<'_>) {
    let path = r"C:\Windows\Fonts\arial.ttf";
    if let Ok(bytes) = std::fs::read(path) {
        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert(
            "arial".to_owned(),
            std::sync::Arc::new(egui::FontData::from_owned(bytes)),
        );
        fonts
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default()
            .insert(0, "arial".to_owned());
        // Configurator UI faces (ui::designer_skin): real 1C uses Tahoma 8pt
        // (11px) for menus/tree and Tahoma Bold for panel captions.
        if let Ok(tahoma) = std::fs::read(r"C:\Windows\Fonts\tahoma.ttf") {
            fonts.font_data.insert(
                "tahoma".to_owned(),
                std::sync::Arc::new(egui::FontData::from_owned(tahoma)),
            );
            let fam = fonts
                .families
                .entry(egui::FontFamily::Name("ui".into()))
                .or_default();
            fam.insert(0, "tahoma".to_owned());
            fam.push("arial".to_owned());
        }
        if let Ok(bold) = std::fs::read(r"C:\Windows\Fonts\tahomabd.ttf") {
            fonts.font_data.insert(
                "tahoma-bold".to_owned(),
                std::sync::Arc::new(egui::FontData::from_owned(bold)),
            );
            let fam = fonts
                .families
                .entry(egui::FontFamily::Name("bold".into()))
                .or_default();
            fam.insert(0, "tahoma-bold".to_owned());
            fam.push("arial".to_owned());
        }
        cc.egui_ctx.set_fonts(fonts);
    }
}

// Drawing primitives (`text`, `btn`, `searchbox`, `search_field`, `form_header`
// and the measured skin constants) now live in `remove_1c::ui` and are
// imported above.



/// True when the process was started without an explicit mode/base/project,
/// i.e. the user launched the application normally: show the 1C-style startup
/// launcher first. Environment variables keep working for automation/tests.
fn launcher_requested() -> bool {
    if std::env::var("REMOVE1C_NO_LAUNCHER").is_ok() {
        return false;
    }
    if std::env::var("REMOVE1C_MODE").ok().filter(|p| !p.trim().is_empty()).is_some() {
        return false;
    }
    for key in ["REMOVE1C_BASE", "REMOVE1C_DT", "REMOVE1C_PROJECT"] {
        if std::env::var(key).ok().filter(|p| !p.trim().is_empty()).is_some() {
            return false;
        }
    }
    true
}

/// Borderless main window chrome shared by designer and enterprise modes:
/// resize from the outer 5 px frame and move by dragging the painted title
/// bar. Done on pointer press (not click): a drag cancels egui's click event,
/// so issuing StartDrag on click never worked for real drags. Double-clicking
/// the title bar toggles maximize, like a native window.
fn handle_window_chrome(
    ctx: &egui::Context,
    rect: egui::Rect,
    pointer: Option<egui::Pos2>,
    designer: bool,
    loading: bool,
) {
    use egui::ViewportCommand as VC;
    let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
    // Resize arrows on the outer frame, like a native window.
    if let Some(pos) = pointer {
        if !maximized {
            if let Some(dir) = resize_dir_at(rect, pos, 5.0) {
                ctx.set_cursor_icon(resize_cursor(dir));
            }
        }
    }
    let pressed = ctx.input(|i| i.pointer.primary_pressed());
    if !pressed {
        return;
    }
    let Some(pos) = pointer else {
        return;
    };
    if !maximized {
        if let Some(d) = resize_dir_at(rect, pos, 5.0) {
            ctx.send_viewport_cmd(VC::BeginResize(d));
            return;
        }
    }
    if loading || !rect.contains(pos) {
        return;
    }
    let (x, y, r) = (rect.left(), rect.top(), rect.right());
    let title_h = if designer { designer_skin::TITLE_H } else { TITLE_H };
    if pos.y < y || pos.y >= y + title_h || pos.x >= r - 84.0 {
        return;
    }
    if !designer {
        // The enterprise title bar hosts the search box: keep it clickable.
        let title_search = egui::Rect::from_min_size(
            egui::pos2(x + rect.width() - 237.0 - 298.0, y + 4.0),
            egui::vec2(298.0, 22.0),
        );
        if title_search.contains(pos) {
            return;
        }
        // The right-hand title icons (history/favorites/menu) are clickable:
        // don't start a window drag from them.
        if pos.x >= r - 241.0 && pos.x < r - 84.0 {
            return;
        }
    }
    let dbl = ctx.input(|i| i.pointer.button_double_clicked(egui::PointerButton::Primary));
    if dbl {
        ctx.send_viewport_cmd(VC::Maximized(!maximized));
    } else {
        ctx.send_viewport_cmd(VC::StartDrag);
    }
}

fn main() -> eframe::Result<()> {
    let show_launcher = launcher_requested();
    let options = if show_launcher {
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([launcher::WIN_W, launcher::WIN_H])
                .with_min_inner_size([launcher::WIN_W, launcher::WIN_H])
                .with_resizable(true)
                .with_decorations(false)
                .with_title("remove-1c — выбор информационной базы"),
            ..Default::default()
        }
    } else {
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([1200.0, 700.0])
                .with_min_inner_size([900.0, 600.0])
                .with_resizable(true)
                .with_decorations(false)
                .with_title("remove-1c"),
            ..Default::default()
        }
    };
    eframe::run_native(
        "remove-1c",
        options,
        Box::new(move |cc| {
            register_arial(cc);
            apply_1c_visuals(&cc.egui_ctx);
            if show_launcher {
                Ok(Box::new(launcher::LauncherApp::new()))
            } else {
                Ok(Box::new(App::default()))
            }
        }),
    )
}
