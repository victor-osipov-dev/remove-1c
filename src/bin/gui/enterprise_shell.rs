//! Data-driven 1C:Enterprise shell for real configurations.
//!
//! When the loaded configuration carries subsystem metadata (class 21), the
//! enterprise client starts like 1C:Enterprise 8.3: a user-selection dialog,
//! a left section panel («Главное» plus the configuration's section-panel
//! subsystems in their `.a` order) and data-driven start/section pages whose
//! links open the existing catalog/document/register screens. Configurations
//! without subsystem metadata (demo/modeled bases) keep the legacy shell.
use super::*;
use remove_1c::core::Db;
use remove_1c::meta::{MetadataRef, Subsystem};

pub(super) const ENT_TITLE_H: f32 = TITLE_H;
pub(super) const ENT_PANEL_W: f32 = 204.0;
const ENT_ROW_H: f32 = 38.0;
const ITEM_H: f32 = 24.0;
const HEAD_H: f32 = 30.0;
const COL_GAP: f32 = 28.0;
const SIDE_PAD: f32 = 28.0;
const HOME_LIMIT: usize = 14;
const LOGIN_ROW_H: f32 = 26.0;
const LOGIN_MAX_ROWS: usize = 8;

const PAGE_BG: egui::Color32 = egui::Color32::from_rgb(0xF4, 0xF4, 0xF4);
const PANEL_BG: egui::Color32 = egui::Color32::from_rgb(0xEC, 0xEC, 0xEC);
const PANEL_BORDER: egui::Color32 = egui::Color32::from_rgb(0xC6, 0xC6, 0xC6);
const PANEL_ACTIVE: egui::Color32 = egui::Color32::from_rgb(0xD7, 0xE6, 0xF7);
const PANEL_ACCENT: egui::Color32 = egui::Color32::from_rgb(0x3C, 0x7C, 0xC8);
const PANEL_HOVER: egui::Color32 = egui::Color32::from_rgb(0xE2, 0xE2, 0xE2);
const LINK_COLOR: egui::Color32 = egui::Color32::from_rgb(0x1F, 0x4E, 0x9A);
const LINK_HOVER: egui::Color32 = egui::Color32::from_rgb(0x0B, 0x2F, 0x6E);
const GROUP_COLOR: egui::Color32 = egui::Color32::from_rgb(0x33, 0x55, 0x82);
const HEAD_COLOR: egui::Color32 = egui::Color32::from_rgb(0x1A, 0x1A, 0x1A);
const MUTED_TEXT: egui::Color32 = egui::Color32::from_rgb(0x60, 0x60, 0x60);
const SEPARATOR: egui::Color32 = egui::Color32::from_rgb(0xD6, 0xD6, 0xD6);

/// Kind of an object shown on an enterprise section page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EntItemKind {
    Catalog,
    Document,
    Register,
    Report,
    DataProcessor,
}

impl EntItemKind {
    pub(super) fn label(self) -> &'static str {
        match self {
            EntItemKind::Catalog => "Справочник",
            EntItemKind::Document => "Документ",
            EntItemKind::Register => "Регистр",
            EntItemKind::Report => "Отчет",
            EntItemKind::DataProcessor => "Обработка",
        }
    }

    /// Stable code used in the persisted enterprise state file.
    pub(super) fn code(self) -> &'static str {
        match self {
            EntItemKind::Catalog => "catalog",
            EntItemKind::Document => "document",
            EntItemKind::Register => "register",
            EntItemKind::Report => "report",
            EntItemKind::DataProcessor => "processor",
        }
    }

    pub(super) fn from_code(code: &str) -> Option<EntItemKind> {
        match code {
            "catalog" => Some(EntItemKind::Catalog),
            "document" => Some(EntItemKind::Document),
            "register" => Some(EntItemKind::Register),
            "report" => Some(EntItemKind::Report),
            "processor" => Some(EntItemKind::DataProcessor),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct EntItem {
    pub name: String,
    pub title: String,
    pub kind: EntItemKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct EntGroup {
    pub title: String,
    pub items: Vec<EntItem>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct EntSection {
    /// `home` for «Главное», otherwise the subsystem metadata name.
    pub id: String,
    pub title: String,
    pub home: bool,
    pub groups: Vec<EntGroup>,
}

/// Page shown for a report/data processor link: the object metadata (module,
/// forms, their elements/commands) and an inline form-structure preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct EntObjectPage {
    pub name: String,
    pub title: String,
    pub kind: EntItemKind,
    pub section_title: String,
    /// Form selected via «Открыть форму» (shows its structure inline).
    pub selected_form: Option<String>,
}

/// Summary of one metadata form shown on a report/data-processor page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct EntFormInfo {
    pub name: String,
    pub kind_label: String,
    pub elements: usize,
    pub commands: usize,
    pub module_source: String,
    pub procedures: Vec<String>,
    pub command_names: Vec<String>,
    pub element_lines: Vec<String>,
    pub attribute_lines: Vec<String>,
    pub command_lines: Vec<String>,
}

/// Parses a BSL module and returns its routine names (empty on parse errors).
pub(super) fn ent_module_procedures(source: &str) -> Vec<String> {
    if source.trim().is_empty() {
        return Vec::new();
    }
    remove_1c::lang::parse_module(source)
        .map(|module| module.functions.into_iter().map(|f| f.name).collect())
        .unwrap_or_default()
}

/// Runs a zero-argument procedure of a report/data-processor BSL module with
/// a mutable working copy of `Db`; returns its printed output on success.
pub(super) fn ent_run_page_procedure(
    db: &mut Db,
    source: &str,
    proc_name: &str,
) -> Result<String, String> {
    let combined = format!("{}\n{}();", source, proc_name);
    let result = remove_1c::lang::run_module_with_db_mut(db, &combined)
        .map_err(|e| e.to_string())?;
    if result.output.is_empty() {
        Ok(format!("{} выполнен", proc_name))
    } else {
        Ok(result.output.join(" | "))
    }
}

/// Lists zero-parameter procedures of a module.
pub(super) fn ent_first_no_arg_procedure(source: &str) -> Option<String> {
    let module = remove_1c::lang::parse_module(source).ok()?;
    module
        .functions
        .into_iter()
        .find(|f| f.params.is_empty() && !f.is_function)
        .map(|f| f.name)
}

/// Opens the managed form runtime of a report/data-processor page
/// (`form_name = None` selects the first configured form or the generated
/// default form when the object has no forms).
pub(super) fn open_ent_report_form(
    db: &mut Db,
    page: &EntObjectPage,
    form_name: Option<&str>,
) -> Result<remove_1c::forms::ObjectForm, String> {
    remove_1c::forms::ObjectForm::open(db, &page.name, form_name).map_err(|e| e.to_string())
}

#[allow(dead_code)]
impl App {
    /// Runs a command of the open report/data-processor form (the same call
    /// the form window command buttons make). Returns `true` on success.
    pub(super) fn ent_report_form_command(&mut self, action: &str) -> bool {
        let Some(mut shell) = self.enterprise_shell.take() else {
            return false;
        };
        let mut ok = false;
        let mut closed = false;
        if let Some(form) = shell.report_form.as_mut() {
            ok = form.apply_command(action, &mut self.session.db).is_ok();
            closed = form.closed;
        }
        if closed {
            shell.report_form = None;
            if let Some(pg) = shell.page.as_mut() {
                pg.selected_form = None;
            }
        }
        if ok {
            self.persist_data_snapshot();
        }
        self.enterprise_shell = Some(shell);
        ok
    }

    /// Runs a module procedure of the open report/data-processor form.
    pub(super) fn ent_report_form_run_procedure(&mut self, name: &str) -> bool {
        let Some(mut shell) = self.enterprise_shell.take() else {
            return false;
        };
        let mut ok = false;
        if let Some(form) = shell.report_form.as_mut() {
            ok = form.run_procedure(&mut self.session.db, name).is_ok();
        }
        if ok {
            self.persist_data_snapshot();
        }
        self.enterprise_shell = Some(shell);
        ok
    }

    /// Opens the existing report preview/export window with the result table
    /// of the open report/data-processor form.
    pub(super) fn ent_report_form_preview(&mut self) -> bool {
        let Some(shell) = self.enterprise_shell.as_ref() else {
            return false;
        };
        let Some(form) = shell.report_form.as_ref() else {
            return false;
        };
        let Some(table) = form.visible_result_table() else {
            return false;
        };
        let page_title = shell
            .page
            .as_ref()
            .map(|p| p.title.clone())
            .unwrap_or_default();
        let title = format!("{} — {}", page_title, form.window_title());
        let dir = self.report_export_dir();
        report_ui::open_with_dir(title, table, dir);
        true
    }

    /// Closes the open report/data-processor form window.
    pub(super) fn ent_close_report_form(&mut self) {
        if let Some(shell) = self.enterprise_shell.as_mut() {
            shell.report_form = None;
            if let Some(pg) = shell.page.as_mut() {
                pg.selected_form = None;
            }
        }
    }
}

fn layout_element_kind_label(
    element: &remove_1c::meta::form_layout::FormLayoutElement,
) -> &'static str {
    use remove_1c::meta::form_layout::FormLayoutElementKind as K;
    match element.kind {
        K::Group | K::ButtonGroup => "Группа",
        K::Pages => "Страницы",
        K::Page => "Страница",
        K::CommandBar => "Командная панель",
        K::ContextMenu => "Контекстное меню",
        K::Button => "Кнопка",
        K::Field => "Поле",
        K::CheckBox => "Флажок",
        K::Label => "Надпись",
        K::Decoration => "Декорация",
        K::Table => "Таблица",
        K::SearchString => "Строка поиска",
        K::ViewState => "Состояние просмотра",
        K::SearchControl => "Управление поиском",
        K::ExtendedTooltip => "Подсказка",
        K::Unknown => match element.tag {
            28 | 29 | 30 | 31 => "Кнопка",
            17 | 18 | 19 | 20 | 21 | 22 => "Группа",
            32 | 33 | 34 | 35 | 37 => "Поле",
            47 | 48 | 49 | 50 | 51 | 53 | 54 | 55 => "Таблица",
            8 | 10 | 11 | 12 => "Надпись",
            _ => "Элемент",
        },
    }
}

/// Builds summaries of the forms configured on an object.
pub(super) fn ent_form_infos(obj: &remove_1c::meta::MetadataObject) -> Vec<EntFormInfo> {
    obj.forms
        .iter()
        .map(|form| {
            let module_source = if !form.module.trim().is_empty() {
                form.module.clone()
            } else {
                form.layout
                    .as_ref()
                    .map(|l| l.module.clone())
                    .unwrap_or_default()
            };
            let procedures = ent_module_procedures(&module_source);
            let mut elements = 0usize;
            let mut commands = 0usize;
            let mut command_names: Vec<String> = Vec::new();
            let mut element_lines = Vec::new();
            let mut attribute_lines = Vec::new();
            let mut command_lines = Vec::new();
            if let Some(layout) = form.layout.as_ref() {
                elements = layout.elements.len();
                let add_command_name = |names: &mut Vec<String>, name: &str| {
                    if !name.trim().is_empty()
                        && !names.iter().any(|n| n.eq_ignore_ascii_case(name))
                    {
                        names.push(name.to_string());
                    }
                };
                for element in &layout.elements {
                    let is_button = element.kind
                        == remove_1c::meta::form_layout::FormLayoutElementKind::Button
                        || (element.kind
                            == remove_1c::meta::form_layout::FormLayoutElementKind::Unknown
                            && matches!(element.tag, 28 | 29 | 31));
                    if is_button {
                        add_command_name(&mut command_names, &element.name);
                    }
                }
                for command in &layout.commands {
                    add_command_name(&mut command_names, &command.name);
                    if command_lines.len() < 60 {
                        let title = if command.title.trim().is_empty() {
                            command.name.as_str()
                        } else {
                            command.title.as_str()
                        };
                        command_lines.push(if title == command.name {
                            format!("Команда: {}", command.name)
                        } else {
                            format!("Команда: {} — {}", command.name, title)
                        });
                    }
                }
                commands = command_names.len();
                for attribute in &layout.attributes {
                    if attribute_lines.len() >= 60 {
                        break;
                    }
                    let title = attribute
                        .title
                        .as_deref()
                        .map(str::trim)
                        .filter(|t| !t.is_empty() && *t != attribute.name);
                    let hint = attribute
                        .ty_hint
                        .as_deref()
                        .filter(|h| !h.trim().is_empty());
                    let mut line = format!("Реквизит: {}", attribute.name);
                    if let Some(title) = title {
                        line.push_str(&format!(" — {}", title));
                    }
                    if let Some(hint) = hint {
                        line.push_str(&format!(" [{}]", hint));
                    }
                    if attribute.main {
                        line.push_str(" (основной)");
                    }
                    if !attribute.columns.is_empty() {
                        line.push_str(&format!(", колонок: {}", attribute.columns.len()));
                    }
                    attribute_lines.push(line);
                }
                for element in layout.elements.iter().take(160) {
                    let kind = layout_element_kind_label(element);
                    let title = element
                        .title
                        .as_deref()
                        .map(str::trim)
                        .filter(|t| !t.is_empty() && *t != element.name);
                    let mut line = format!("{}: {}", kind, element.name);
                    if let Some(title) = title {
                        line.push_str(&format!(" — {}", title));
                    }
                    if let Some(path) = element
                        .data_path
                        .as_deref()
                        .filter(|p| !p.trim().is_empty() && *p != element.name)
                    {
                        line.push_str(&format!(" → {}", path));
                    }
                    element_lines.push(line);
                }
                if layout.elements.len() > 160 {
                    element_lines.push(format!(
                        "… ещё {} элементов",
                        layout.elements.len() - 160
                    ));
                }
            }
            if !procedures.is_empty() && command_names.is_empty() {
                command_names.extend(procedures.iter().cloned());
                commands = command_names.len();
            }
            EntFormInfo {
                name: form.name.clone(),
                kind_label: form_kind_label(form.kind).to_string(),
                elements,
                commands,
                module_source,
                procedures,
                command_names,
                element_lines,
                attribute_lines,
                command_lines,
            }
        })
        .collect()
}

/// Cached object information page data: attribute/tabular counts, form
/// summaries (parsed modules/layouts) and object module procedures. Building
/// this per frame cloned the whole metadata object and re-parsed all form
/// modules; the shell caches it per object name now.
pub(super) struct EntPageCache {
    pub attr_count: usize,
    pub ts_count: usize,
    pub forms: Vec<EntFormInfo>,
    pub module: String,
    pub procedures: Vec<String>,
}

pub(super) fn build_ent_page_cache(db: &Db, name: &str) -> EntPageCache {
    let obj = db.config.object(name);
    let forms = obj.map(ent_form_infos).unwrap_or_default();
    let module = obj.map(|o| o.module.clone()).unwrap_or_default();
    let procedures = ent_module_procedures(&module);
    EntPageCache {
        attr_count: obj.map(|o| o.attributes.len()).unwrap_or(0),
        ts_count: obj.map(|o| o.tabular_sections.len()).unwrap_or(0),
        forms,
        module,
        procedures,
    }
}

/// Cheap signature of everything `home_blocks` depends on: object counts and
/// row counts of every data map. Data changes (writes/deletes) change the
/// counts and invalidate the cached start-page blocks.
pub(super) fn home_blocks_signature(db: &Db, sections: &[EntSection]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let mut mix = |value: u64| {
        hash ^= value;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    };
    mix(db.config.objects.len() as u64);
    mix(sections.len() as u64);
    for sec in sections {
        mix(sec.groups.len() as u64);
        for group in &sec.groups {
            mix(group.items.len() as u64);
        }
    }
    mix(db.documents.len() as u64);
    for rows in db.documents.values() {
        mix(rows.len() as u64);
    }
    mix(db.catalogs.len() as u64);
    for rows in db.catalogs.values() {
        mix(rows.len() as u64);
    }
    mix(db.registers.len() as u64);
    for rows in db.registers.values() {
        mix(rows.len() as u64);
    }
    mix(db.information_registers.len() as u64);
    for rows in db.information_registers.values() {
        mix(rows.len() as u64);
    }
    hash
}

#[derive(Clone, Debug)]
pub(super) struct EntShell {
    pub sections: Vec<EntSection>,
    pub users: Vec<String>,
    /// Logged-in user; `None` keeps the modal «Выбор пользователя» dialog open.
    pub user: Option<String>,
    pub login_sel: usize,
    /// Last login failure shown in the modal user-selection dialog.
    pub login_error: Option<String>,
    pub active: usize,
    pub scroll: f32,
    pub page: Option<EntObjectPage>,
    /// Title-bar global search: open popup, query, highlighted result.
    pub search_open: bool,
    pub search_query: String,
    pub search_sel: usize,
    /// Request keyboard focus for the search field on the next frame.
    pub search_focus: bool,
    /// User favorites («Избранное»): sections and objects.
    pub favorites: Vec<EntPlace>,
    /// Recently visited sections/objects, most recent first (capped).
    pub history: Vec<EntPlace>,
    /// Open title-bar popover (favorites/history/menu/about).
    pub top_panel: EntTopPanel,
    /// Open managed form (runtime) of the report/data processor shown by the
    /// current object page, if any.
    pub report_form: Option<remove_1c::forms::ObjectForm>,
}

/// Ctrl+Shift+F (the 1C global-search shortcut). Non-Latin keyboard layouts
/// (e.g. Russian) report a Cyrillic logical key, so the physical F key counts.
pub(super) fn ent_search_shortcut(ev: &egui::Event) -> bool {
    matches!(
        ev,
        egui::Event::Key {
            key,
            physical_key,
            pressed: true,
            modifiers,
            ..
        } if (*key == egui::Key::F || *physical_key == Some(egui::Key::F))
            && (modifiers.ctrl || modifiers.command)
            && modifiers.shift
    )
}

/// Maximum number of rows in the title-bar search dropdown.
pub(super) const SEARCH_LIMIT: usize = 10;

/// A title-bar search hit: a panel section or an object link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum EntSearchHit {
    Section { index: usize },
    Item { item: EntItem, section: Option<usize> },
}

/// One row of the search dropdown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct EntSearchResult {
    pub hit: EntSearchHit,
    pub title: String,
    pub kind_label: String,
    pub section_title: Option<String>,
}

/// A navigable place remembered in favorites and history: a panel section
/// or an object (with the owning section when known).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum EntPlace {
    Section {
        id: String,
        title: String,
    },
    Item {
        item: EntItem,
        section_id: Option<String>,
        section_title: Option<String>,
    },
}

impl EntPlace {
    pub(super) fn title(&self) -> &str {
        match self {
            EntPlace::Section { title, .. } => title,
            EntPlace::Item { item, .. } => &item.title,
        }
    }

    pub(super) fn subtitle(&self) -> String {
        match self {
            EntPlace::Section { .. } => "Раздел".to_string(),
            EntPlace::Item {
                item,
                section_title,
                ..
            } => match section_title {
                Some(st) => format!("{} · {}", item.kind.label(), st),
                None => item.kind.label().to_string(),
            },
        }
    }
}

/// Popover opened from the title-bar icons or ☰ menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EntTopPanel {
    None,
    Favorites,
    History,
    Menu,
    About,
}

/// Deferred favorites/history mutation from a shell frame (the shell state is
/// taken out of `App` while painting, so clicks are applied afterwards through
/// the persisting `ent_*` methods).
enum EntPlaceAction {
    ToggleFavorite(EntPlace),
    RemoveFavorite(usize),
    ClearFavorites,
    ClearHistory,
}

pub(super) fn toggle_favorite(list: &mut Vec<EntPlace>, place: EntPlace) -> bool {
    if let Some(pos) = list.iter().position(|p| p == &place) {
        list.remove(pos);
        false
    } else {
        list.push(place);
        true
    }
}

/// Cap on remembered history entries.
pub(super) const HISTORY_LIMIT: usize = 30;

pub(super) fn push_history(list: &mut Vec<EntPlace>, place: EntPlace) {
    list.retain(|p| p != &place);
    list.insert(0, place);
    list.truncate(HISTORY_LIMIT);
}

/// Hit rectangles of the right-hand title-bar icons: 1 = «↺» (history),
/// 2 = «☆» (favorites), 3 = «☰» (menu). Slot 0 is not drawn in the shell.
pub(super) fn ent_title_icon_rects(x: f32, y: f32, w: f32) -> [egui::Rect; 4] {
    let base = x + w - 237.0;
    let mut out = [egui::Rect::NOTHING; 4];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = egui::Rect::from_min_size(
            egui::pos2(base + i as f32 * 34.0 - 7.0, y + 2.0),
            egui::vec2(28.0, 26.0),
        );
    }
    out
}

fn ent_object_display_title(cfg: &Configuration, name: &str) -> String {
    cfg.object(name)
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

/// Geometry of a title-bar popover anchored under the right-hand icons.
pub(super) fn ent_top_panel_rect(
    window: egui::Rect,
    kind: EntTopPanel,
    rows: usize,
) -> egui::Rect {
    let w: f32 = match kind {
        EntTopPanel::Favorites | EntTopPanel::History => 380.0,
        EntTopPanel::Menu => 320.0,
        EntTopPanel::About => 340.0,
        EntTopPanel::None => return egui::Rect::NOTHING,
    };
    let w = w.min((window.width() - 16.0).max(200.0));
    let h = match kind {
        EntTopPanel::Favorites | EntTopPanel::History => {
            let body = if rows == 0 {
                48.0
            } else {
                rows.min(10) as f32 * 30.0 + 4.0
            };
            34.0 + body + 38.0
        }
        EntTopPanel::Menu => rows.max(1) as f32 * 28.0 + 8.0,
        EntTopPanel::About => 136.0,
        EntTopPanel::None => 0.0,
    };
    let top = window.top() + ENT_TITLE_H + 2.0;
    let right = window.right() - 8.0;
    let max_h = (window.bottom() - top - 8.0).max(40.0);
    egui::Rect::from_min_size(egui::pos2(right - w, top), egui::vec2(w, h.min(max_h)))
}

/// Row rectangles of a popover (favorites/history rows or ☰ menu items).
pub(super) fn ent_top_panel_row_rects(
    popup: egui::Rect,
    kind: EntTopPanel,
    rows: usize,
) -> Vec<egui::Rect> {
    match kind {
        EntTopPanel::Favorites | EntTopPanel::History => (0..rows.min(10))
            .map(|i| {
                egui::Rect::from_min_size(
                    egui::pos2(popup.left() + 4.0, popup.top() + 34.0 + i as f32 * 30.0),
                    egui::vec2(popup.width() - 8.0, 28.0),
                )
            })
            .collect(),
        EntTopPanel::Menu => (0..rows)
            .map(|i| {
                egui::Rect::from_min_size(
                    egui::pos2(popup.left() + 4.0, popup.top() + 8.0 + i as f32 * 28.0),
                    egui::vec2(popup.width() - 8.0, 26.0),
                )
            })
            .collect(),
        _ => Vec::new(),
    }
}

pub(super) fn ent_top_panel_footer_rect(popup: egui::Rect) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(popup.left() + 16.0, popup.bottom() - 32.0),
        egui::vec2(popup.width() - 32.0, 24.0),
    )
}

/// Remove (✕) button of a favorites row.
pub(super) fn ent_top_panel_remove_rect(row: egui::Rect) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(row.right() - 26.0, row.top() + 3.0),
        egui::vec2(22.0, 22.0),
    )
}

fn search_rank(title: &str, name: &str, query: &str) -> Option<u8> {
    let t = title.to_lowercase();
    let n = name.to_lowercase();
    if t == query {
        Some(0)
    } else if t.starts_with(query) {
        Some(1)
    } else if t.contains(query) {
        Some(2)
    } else if n == query {
        Some(3)
    } else if n.starts_with(query) {
        Some(4)
    } else if n.contains(query) {
        Some(5)
    } else {
        None
    }
}

/// Search sections, section objects and remaining configuration objects
/// (catalogs, documents, registers) by title or metadata name. Exact matches
/// rank first, then prefixes, then substrings; section objects win over the
/// duplicate configuration-level object.
pub(super) fn ent_search(
    shell: &EntShell,
    cfg: &Configuration,
    query: &str,
    limit: usize,
) -> Vec<EntSearchResult> {
    let q = query.trim().to_lowercase();
    if q.is_empty() || limit == 0 {
        return Vec::new();
    }
    struct Ranked {
        rank: u8,
        order: usize,
        title: String,
        result: EntSearchResult,
    }
    let mut out: Vec<Ranked> = Vec::new();
    let mut seen: HashSet<(u8, String)> = HashSet::new();
    for (idx, sec) in shell.sections.iter().enumerate() {
        if sec.home {
            continue;
        }
        if let Some(rank) = search_rank(&sec.title, &sec.id, &q) {
            out.push(Ranked {
                rank,
                order: idx,
                title: sec.title.to_lowercase(),
                result: EntSearchResult {
                    hit: EntSearchHit::Section { index: idx },
                    title: sec.title.clone(),
                    kind_label: "Раздел".into(),
                    section_title: None,
                },
            });
        }
    }
    let mut order = 1000usize;
    for (idx, sec) in shell.sections.iter().enumerate() {
        for group in &sec.groups {
            for item in &group.items {
                if !seen.insert((item.kind as u8, item.name.clone())) {
                    continue;
                }
                order += 1;
                if let Some(rank) = search_rank(&item.title, &item.name, &q) {
                    out.push(Ranked {
                        rank,
                        order,
                        title: item.title.to_lowercase(),
                        result: EntSearchResult {
                            hit: EntSearchHit::Item {
                                item: item.clone(),
                                section: Some(idx),
                            },
                            title: item.title.clone(),
                            kind_label: item.kind.label().into(),
                            section_title: Some(sec.title.clone()),
                        },
                    });
                }
            }
        }
    }
    for obj in &cfg.objects {
        let Some(item) = object_item(obj) else {
            continue;
        };
        if !seen.insert((item.kind as u8, item.name.clone())) {
            continue;
        }
        order += 1;
        if let Some(rank) = search_rank(&item.title, &item.name, &q) {
            let kind_label = item.kind.label().to_string();
            let title = item.title.clone();
            out.push(Ranked {
                rank,
                order,
                title: title.to_lowercase(),
                result: EntSearchResult {
                    hit: EntSearchHit::Item {
                        item,
                        section: None,
                    },
                    title,
                    kind_label,
                    section_title: None,
                },
            });
        }
    }
    out.sort_by(|a, b| {
        a.rank
            .cmp(&b.rank)
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.order.cmp(&b.order))
    });
    out.truncate(limit);
    out.into_iter().map(|r| r.result).collect()
}

pub(super) fn ent_title_search_rect(x: f32, y: f32, w: f32) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(x + w - 237.0 - 298.0, y + 4.0),
        egui::vec2(298.0, 22.0),
    )
}

pub(super) fn ent_search_clear_rect(title_search: egui::Rect) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(title_search.right() - 20.0, title_search.top() + 3.0),
        egui::vec2(16.0, 16.0),
    )
}

/// Search-results dropdown under the title-bar search box, right-aligned to
/// the box and kept inside the window.
pub(super) fn ent_search_popup_rect(
    window: egui::Rect,
    title_search: egui::Rect,
    results: usize,
) -> egui::Rect {
    let width = 520.0f32.min((window.width() - 24.0).max(240.0));
    let right = title_search.right().min(window.right() - 6.0);
    let left = (right - width).max(window.left() + 6.0);
    let top = title_search.bottom() + 4.0;
    let header = if results > 0 { 24.0 } else { 0.0 };
    let needed = header + results.max(1) as f32 * 26.0 + 8.0;
    let max_h = (window.bottom() - top - 12.0).max(40.0);
    let height = needed.min(max_h);
    egui::Rect::from_min_size(egui::pos2(left, top), egui::vec2(right - left, height))
}

pub(super) fn ent_search_row_rects(popup: egui::Rect, results: usize) -> Vec<egui::Rect> {
    let header = if results > 0 { 24.0 } else { 0.0 };
    (0..results)
        .map(|i| {
            egui::Rect::from_min_size(
                egui::pos2(popup.left() + 2.0, popup.top() + header + 2.0 + i as f32 * 26.0),
                egui::vec2(popup.width() - 4.0, 26.0),
            )
        })
        .collect()
}

/// A block of links on the start/section page (heading + items).
#[derive(Clone, Debug, PartialEq)]
pub(super) struct EntPageBlock {
    pub title: String,
    pub items: Vec<EntItem>,
    /// Items beyond the shown limit («и ещё N»).
    pub more: usize,
}

/// Geometry of a flowed page, relative to the body's top-left corner.
#[derive(Clone, Debug, Default)]
pub(super) struct EntLayout {
    pub col_w: f32,
    pub headers: Vec<(usize, egui::Pos2)>,
    pub items: Vec<(usize, usize, egui::Rect)>,
    pub more: Vec<(usize, egui::Pos2)>,
    pub content_h: f32,
}

/// Shorten `text` to fit `max_w` pixels, appending `…` when truncated.
fn fit_text(p: &egui::Painter, text: &str, font: egui::FontId, max_w: f32) -> String {
    if max_w <= 0.0 {
        return String::new();
    }
    let full_w = p
        .layout_no_wrap(text.to_string(), font.clone(), egui::Color32::BLACK)
        .size()
        .x;
    if full_w <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lo = 0usize;
    let mut hi = chars.len();
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let mut cand: String = chars[..mid].iter().collect();
        cand.push('…');
        let w = p
            .layout_no_wrap(cand, font.clone(), egui::Color32::BLACK)
            .size()
            .x;
        if w <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut out: String = chars[..lo].iter().collect::<String>().trim_end().to_string();
    if !out.is_empty() && out.chars().count() == chars.len() {
        // Even the last character alone overflows together with the ellipsis.
        out.pop();
    }
    out.push('…');
    out
}

fn display_title(synonym: &str, name: &str) -> String {
    let syn = synonym.trim();
    if syn.is_empty() {
        name.to_string()
    } else {
        syn.to_string()
    }
}

fn object_item(obj: &MetadataObject) -> Option<EntItem> {
    let kind = match obj.kind {
        ObjectKind::Catalog => EntItemKind::Catalog,
        ObjectKind::Document => EntItemKind::Document,
        ObjectKind::AccumulationRegister | ObjectKind::InformationRegister => {
            EntItemKind::Register
        }
        _ => return None,
    };
    Some(EntItem {
        name: obj.name.clone(),
        title: display_title(&obj.synonym, &obj.name),
        kind,
    })
}

/// Resolve one subsystem content reference. Catalog/document/register links
/// resolve through the loaded metadata objects (so their list screens always
/// exist); reports and data processors are recognized by metadata class code
/// (19/17) even though their forms are not part of the model.
fn item_from_ref(cfg: &Configuration, r: &MetadataRef) -> Option<EntItem> {
    let title = display_title(&r.synonym, &r.name);
    if let Some(obj) = cfg.objects.iter().find(|o| o.name == r.name) {
        let kind = match obj.kind {
            ObjectKind::Catalog => EntItemKind::Catalog,
            ObjectKind::Document => EntItemKind::Document,
            ObjectKind::AccumulationRegister | ObjectKind::InformationRegister => {
                EntItemKind::Register
            }
            _ => return None,
        };
        return Some(EntItem {
            name: r.name.clone(),
            title,
            kind,
        });
    }
    let kind = match r.kind_code {
        19 => EntItemKind::Report,
        17 => EntItemKind::DataProcessor,
        _ => return None,
    };
    Some(EntItem {
        name: r.name.clone(),
        title,
        kind,
    })
}

fn collect_ent_groups(
    cfg: &Configuration,
    def: &Subsystem,
    depth: usize,
    seen: &mut HashSet<(u8, String)>,
    out: &mut Vec<EntGroup>,
) {
    if depth > 12 {
        return;
    }
    let mut items = Vec::new();
    for r in &def.content {
        if let Some(item) = item_from_ref(cfg, r) {
            if seen.insert((item.kind as u8, item.name.clone())) {
                items.push(item);
            }
        }
    }
    if !items.is_empty() {
        out.push(EntGroup {
            title: display_title(&def.synonym, &def.name),
            items,
        });
    }
    if !def.child_guids.is_empty() {
        // Names may repeat across the configuration: follow the child GUIDs
        // decoded from the subsystem metadata (children are listed in the same
        // order as their names).
        for cg in &def.child_guids {
            if let Some(child) = cfg
                .subsystem_defs
                .iter()
                .find(|c| c.guid.eq_ignore_ascii_case(cg))
            {
                collect_ent_groups(cfg, child, depth + 1, seen, out);
            }
        }
    } else {
        // Hand-built/test metadata without GUID links: fall back to names.
        for child_name in &def.children {
            if let Some(child) = cfg
                .subsystem_defs
                .iter()
                .find(|c| c.name == *child_name && c.parent.as_deref() == Some(def.name.as_str()))
            {
                collect_ent_groups(cfg, child, depth + 1, seen, out);
            }
        }
    }
}

/// Build the enterprise shell sections from the configuration's subsystem
/// metadata: synthetic «Главное» first, then the section-panel subsystems in
/// their interface order. Sections with no resolvable object links (e.g.
/// «Обмен данными с ТиС») are omitted; legacy `Интерфейс77*` subsystems are
/// never shown. Returns empty when the configuration has no subsystem metadata
/// (caller keeps the legacy shell).
pub(super) fn build_ent_sections(cfg: &Configuration) -> Vec<EntSection> {
    if cfg.subsystem_defs.is_empty() {
        return Vec::new();
    }
    let mut sections = vec![EntSection {
        id: "home".into(),
        title: "Главное".into(),
        home: true,
        groups: Vec::new(),
    }];
    let names: Vec<String> = if !cfg.subsystems.is_empty() {
        cfg.subsystems.clone()
    } else {
        let mut tops: Vec<&Subsystem> = cfg
            .subsystem_defs
            .iter()
            .filter(|s| s.parent.is_none() && !s.name.starts_with("Интерфейс77"))
            .collect();
        tops.sort_by(|a, b| {
            a.panel_order
                .cmp(&b.panel_order)
                .then_with(|| a.name.cmp(&b.name))
        });
        tops.into_iter().map(|s| s.name.clone()).collect()
    };
    for name in names {
        if name.starts_with("Интерфейс77") {
            continue;
        }
        let Some(def) = cfg
            .subsystem_defs
            .iter()
            .find(|s| s.name == name && s.parent.is_none())
            .or_else(|| cfg.subsystem_defs.iter().find(|s| s.name == name))
        else {
            continue;
        };
        let mut seen = HashSet::new();
        let mut groups = Vec::new();
        collect_ent_groups(cfg, def, 0, &mut seen, &mut groups);
        if groups.is_empty() {
            continue;
        }
        sections.push(EntSection {
            id: def.name.clone(),
            title: display_title(&def.synonym, &def.name),
            home: false,
            groups,
        });
    }
    sections
}

/// Users offered by the login dialog.
///
/// When the infobase has modeled users (roles/users applied from a
/// configuration), only enabled modeled users are offered, in canonical
/// `RightsManager` order. Otherwise (demo/real bases without modeled users)
/// the legacy behavior applies: entries of user catalogs/registers of the
/// loaded infobase, else the built-in administrator account.
pub(super) fn enterprise_users(db: &Db) -> Vec<String> {
    if db.rights().has_users() {
        let rights = db.rights();
        return rights
            .user_names()
            .into_iter()
            .filter(|name| rights.user(name).map(|u| !u.disabled).unwrap_or(false))
            .map(str::to_string)
            .collect();
    }
    fn add(names: &mut Vec<String>, raw: &str) {
        let s = raw.trim();
        if s.is_empty() {
            return;
        }
        if !names.iter().any(|n| n.eq_ignore_ascii_case(s)) {
            names.push(s.to_string());
        }
    }
    fn string_attr(item: &remove_1c::core::CatalogItem) -> Option<&str> {
        for key in ["Наименование", "ФИО", "Пользователь"] {
            if let Some(Value::String(s)) = item.attrs.get(key) {
                if !s.trim().is_empty() {
                    return Some(s.as_str());
                }
            }
        }
        None
    }
    fn record_user(rec: &remove_1c::core::InformationRecord) -> Option<&str> {
        for key in [
            "Наименование",
            "Пользователь",
            "ПользовательИнформационнойБазы",
            "ПользовательИБ",
            "ФизическоеЛицо",
            "Сотрудник",
        ] {
            let v = rec.dims.get(key).or_else(|| rec.resources.get(key));
            if let Some(Value::String(s)) = v {
                if !s.trim().is_empty() {
                    return Some(s.as_str());
                }
            }
        }
        None
    }
    let mut names: Vec<String> = Vec::new();
    for (catalog, items) in &db.catalogs {
        let low = catalog.to_lowercase();
        if !low.contains("пользовател") || low.contains("групп") || low.contains("внешн") {
            continue;
        }
        for item in items {
            if item.marked {
                continue;
            }
            if !item.description.trim().is_empty() {
                add(&mut names, &item.description);
            } else if let Some(name) = string_attr(item) {
                add(&mut names, name);
            }
        }
    }
    for (reg, records) in &db.information_registers {
        let low = reg.to_lowercase();
        if !low.contains("пользовател") || low.contains("настройк") {
            continue;
        }
        for rec in records {
            if let Some(name) = record_user(rec) {
                add(&mut names, name);
            }
        }
    }
    add(&mut names, db.session_user());
    if names.is_empty() {
        names.push("Администратор".to_string());
    }
    names
}

/// Human-readable login failure for an unknown/disabled user.
pub(super) fn ent_login_error_message(db: &Db, user: &str) -> String {
    let name = user.trim();
    if name.is_empty() {
        return "Не удалось войти: имя пользователя не задано".to_string();
    }
    match db.rights().user(name) {
        Some(u) if u.disabled => format!("Пользователь «{}» отключён", u.name),
        Some(u) => format!("Не удалось войти как «{}»", u.name),
        None => format!("Пользователь «{}» не найден", name),
    }
}

pub(super) fn ent_grid_columns(width: f32) -> usize {
    if width >= 760.0 {
        3
    } else if width >= 470.0 {
        2
    } else {
        1
    }
}

/// Flow blocks (heading + item rows) into columns of `col_h` visible height,
/// continuing in a new band of columns when every column is full. Coordinates
/// are relative to `(x, 0)`; `content_h` is the total flowed height.
pub(super) fn layout_ent_blocks(
    blocks: &[EntPageBlock],
    x: f32,
    width: f32,
    col_h: f32,
) -> EntLayout {
    let ncols = ent_grid_columns(width).max(1);
    let col_w = ((width - COL_GAP * (ncols as f32 - 1.0)) / ncols as f32).max(80.0);
    let col_h = col_h.max(HEAD_H + ITEM_H);
    let mut out = EntLayout::default();
    out.col_w = col_w;
    let mut col = 0usize;
    let mut band_top = 0.0f32;
    let mut y = 0.0f32;
    let mut max_bottom = 0.0f32;
    let col_x = |c: usize| x + c as f32 * (col_w + COL_GAP);
    let next_column = |col: &mut usize, band_top: &mut f32, y: &mut f32| {
        *col += 1;
        if *col >= ncols {
            *col = 0;
            *band_top += col_h + 18.0;
        }
        *y = 0.0;
    };
    for (bi, block) in blocks.iter().enumerate() {
        if block.items.is_empty() && block.more == 0 {
            continue;
        }
        if y > 0.0 && y + HEAD_H + ITEM_H > col_h + 0.01 {
            next_column(&mut col, &mut band_top, &mut y);
        }
        out.headers
            .push((bi, egui::pos2(col_x(col), band_top + y)));
        y += HEAD_H;
        for (ii, _) in block.items.iter().enumerate() {
            if y + ITEM_H > col_h + 0.01 {
                next_column(&mut col, &mut band_top, &mut y);
            }
            let rect = egui::Rect::from_min_size(
                egui::pos2(col_x(col), band_top + y),
                egui::vec2(col_w, ITEM_H),
            );
            out.items.push((bi, ii, rect));
            y += ITEM_H;
        }
        if block.more > 0 {
            if y + ITEM_H > col_h + 0.01 {
                next_column(&mut col, &mut band_top, &mut y);
            }
            out.more.push((bi, egui::pos2(col_x(col), band_top + y)));
            y += ITEM_H;
        }
        max_bottom = max_bottom.max(band_top + y);
        y += 12.0;
        max_bottom = max_bottom.max(band_top + y);
    }
    out.content_h = if out.headers.is_empty() {
        0.0
    } else {
        max_bottom + 8.0
    };
    out
}

fn push_home_block(blocks: &mut Vec<EntPageBlock>, title: &str, items: Vec<EntItem>) {
    if items.is_empty() {
        return;
    }
    let more = items.len().saturating_sub(HOME_LIMIT);
    blocks.push(EntPageBlock {
        title: title.to_string(),
        items: items.into_iter().take(HOME_LIMIT).collect(),
        more,
    });
}

fn section_blocks(section: &EntSection) -> Vec<EntPageBlock> {
    section
        .groups
        .iter()
        .map(|g| EntPageBlock {
            title: g.title.clone(),
            items: g.items.clone(),
            more: 0,
        })
        .collect()
}

/// Start-page blocks: documents, catalogs, reports, registers and data
/// processors of the running configuration, with objects that already hold
/// data listed first.
pub(super) fn home_blocks(db: &Db, sections: &[EntSection]) -> Vec<EntPageBlock> {
    let cfg = &db.config;
    let mut blocks = Vec::new();

    let mut docs: Vec<EntItem> = Vec::new();
    for (name, rows) in &db.documents {
        if rows.is_empty() || docs.iter().any(|d| &d.name == name) {
            continue;
        }
        if let Some(obj) = cfg
            .objects
            .iter()
            .find(|o| &o.name == name && o.kind == ObjectKind::Document)
        {
            if let Some(item) = object_item(obj) {
                docs.push(item);
            }
        }
    }
    for obj in cfg.objects.iter().filter(|o| o.kind == ObjectKind::Document) {
        if !docs.iter().any(|d| d.name == obj.name) {
            if let Some(item) = object_item(obj) {
                docs.push(item);
            }
        }
    }
    push_home_block(&mut blocks, "Документы", docs);

    let mut cats: Vec<EntItem> = Vec::new();
    for (name, rows) in &db.catalogs {
        if rows.is_empty() || cats.iter().any(|c| &c.name == name) {
            continue;
        }
        if let Some(obj) = cfg
            .objects
            .iter()
            .find(|o| &o.name == name && o.kind == ObjectKind::Catalog)
        {
            if let Some(item) = object_item(obj) {
                cats.push(item);
            }
        }
    }
    for obj in cfg.objects.iter().filter(|o| o.kind == ObjectKind::Catalog) {
        if !cats.iter().any(|c| c.name == obj.name) {
            if let Some(item) = object_item(obj) {
                cats.push(item);
            }
        }
    }
    push_home_block(&mut blocks, "Справочники", cats);

    let mut reports: Vec<EntItem> = Vec::new();
    let mut procs: Vec<EntItem> = Vec::new();
    for section in sections.iter().filter(|s| !s.home) {
        for group in &section.groups {
            for item in &group.items {
                match item.kind {
                    EntItemKind::Report
                        if !reports.iter().any(|r| r.name == item.name) =>
                    {
                        reports.push(item.clone());
                    }
                    EntItemKind::DataProcessor
                        if !procs.iter().any(|p| p.name == item.name) =>
                    {
                        procs.push(item.clone());
                    }
                    _ => {}
                }
            }
        }
    }
    push_home_block(&mut blocks, "Отчеты", reports);

    let mut regs: Vec<EntItem> = Vec::new();
    for (name, rows) in db
        .registers
        .iter()
        .map(|(n, r)| (n, !r.is_empty()))
        .chain(db.information_registers.iter().map(|(n, r)| (n, !r.is_empty())))
    {
        if !rows || regs.iter().any(|r| &r.name == name) {
            continue;
        }
        if let Some(obj) = cfg.objects.iter().find(|o| {
            &o.name == name
                && matches!(
                    o.kind,
                    ObjectKind::AccumulationRegister | ObjectKind::InformationRegister
                )
        }) {
            if let Some(item) = object_item(obj) {
                regs.push(item);
            }
        }
    }
    for obj in cfg.objects.iter().filter(|o| {
        matches!(
            o.kind,
            ObjectKind::AccumulationRegister | ObjectKind::InformationRegister
        )
    }) {
        if !regs.iter().any(|r| r.name == obj.name) {
            if let Some(item) = object_item(obj) {
                regs.push(item);
            }
        }
    }
    push_home_block(&mut blocks, "Регистры", regs);

    push_home_block(&mut blocks, "Обработки", procs);
    blocks
}

/// User-selection dialog geometry: width capped at 380, height fits up to 8
/// visible users, centered horizontally near the top of the window.
pub(super) fn ent_login_dialog_rect(rect: egui::Rect, n_users: usize) -> egui::Rect {
    let vis = n_users.clamp(1, LOGIN_MAX_ROWS) as f32;
    let w = 380.0f32.min((rect.width() - 40.0).max(260.0));
    let h = 128.0 + vis * LOGIN_ROW_H;
    let x = rect.left() + ((rect.width() - w) / 2.0).max(0.0);
    let y = rect.top() + ((rect.height() - h) * 0.24).max(36.0);
    egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h))
}

pub(super) fn ent_login_list_rect(dlg: egui::Rect, visible_rows: usize) -> egui::Rect {
    let vis = visible_rows.clamp(1, LOGIN_MAX_ROWS) as f32;
    egui::Rect::from_min_size(
        egui::pos2(dlg.left() + 16.0, dlg.top() + 66.0),
        egui::vec2(dlg.width() - 32.0, vis * LOGIN_ROW_H + 4.0),
    )
}

pub(super) fn ent_login_ok_rect(dlg: egui::Rect, visible_rows: usize) -> egui::Rect {
    let list = ent_login_list_rect(dlg, visible_rows);
    egui::Rect::from_min_size(
        egui::pos2(dlg.right() - 16.0 - 88.0, list.bottom() + 16.0),
        egui::vec2(88.0, 26.0),
    )
}

/// Paint a flowed page inside `body` (clipped), scrolled by `scroll` pixels.
/// Returns clickable item rectangles in screen coordinates.
#[allow(clippy::too_many_arguments)]
fn paint_ent_page(
    p: &egui::Painter,
    ctx: &egui::Context,
    body: egui::Rect,
    blocks: &[EntPageBlock],
    layout: &EntLayout,
    scroll: f32,
    pointer: Option<egui::Pos2>,
    interactive: bool,
) -> Vec<(egui::Rect, EntItem)> {
    let cp = p.with_clip_rect(body);
    let oy = body.top() - scroll;
    let mut hits: Vec<(egui::Rect, EntItem)> = Vec::new();
    let mut hovered_any = false;
    let head_font = egui::FontId::proportional(14.0);
    let item_font = egui::FontId::proportional(13.5);
    for (bi, pos) in &layout.headers {
        let Some(block) = blocks.get(*bi) else {
            continue;
        };
        let y = pos.y + oy;
        if y + 20.0 < body.top() || y > body.bottom() {
            continue;
        }
        let title = fit_text(&cp, &block.title, head_font.clone(), (layout.col_w - 4.0).max(20.0));
        let gal = cp.layout_no_wrap(title, head_font.clone(), GROUP_COLOR);
        cp.galley(egui::pos2(pos.x, y), gal, GROUP_COLOR);
    }
    for (bi, ii, rect) in &layout.items {
        let Some(block) = blocks.get(*bi) else {
            continue;
        };
        let Some(item) = block.items.get(*ii) else {
            continue;
        };
        let r = rect.translate(egui::vec2(0.0, oy));
        if r.bottom() < body.top() || r.top() > body.bottom() {
            continue;
        }
        let hovered = interactive
            && pointer
                .map(|pt| r.contains(pt) && body.contains(pt))
                .unwrap_or(false);
        if hovered {
            hovered_any = true;
        }
        let col = if hovered { LINK_HOVER } else { LINK_COLOR };
        let title = fit_text(&cp, &item.title, item_font.clone(), (r.width() - 4.0).max(20.0));
        let gal = cp.layout_no_wrap(title, item_font.clone(), col);
        let text_w = gal.size().x;
        let pos = egui::pos2(r.left(), r.top() + 3.0);
        cp.galley(pos, gal, col);
        if hovered {
            cp.line_segment(
                [
                    egui::pos2(r.left(), r.top() + 20.5),
                    egui::pos2(r.left() + text_w.min(r.width()), r.top() + 20.5),
                ],
                egui::Stroke::new(1.0, LINK_HOVER),
            );
        }
        hits.push((r, item.clone()));
    }
    for (bi, pos) in &layout.more {
        let Some(block) = blocks.get(*bi) else {
            continue;
        };
        if block.more == 0 {
            continue;
        }
        let y = pos.y + oy;
        if y + 20.0 < body.top() || y > body.bottom() {
            continue;
        }
        let label = format!("и ещё {}", block.more);
        cp.text(
            egui::pos2(pos.x, y + 4.0),
            egui::Align2::LEFT_TOP,
            label,
            egui::FontId::proportional(12.5),
            MUTED_TEXT,
        );
    }
    if hovered_any {
        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    hits
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EntIcon {
    Home,
    People,
    Bank,
    Cart,
    Box,
    Gear,
    Building,
    Wallet,
    List,
    Chart,
    Book,
    Folder,
}

fn section_icon(id: &str) -> EntIcon {
    match id {
        "home" => EntIcon::Home,
        "Руководителю" => EntIcon::People,
        "БанкИКасса" => EntIcon::Bank,
        "Продажи" => EntIcon::Cart,
        "Покупки" => EntIcon::Box,
        "Склад" => EntIcon::Box,
        "Производство" => EntIcon::Gear,
        "ОСИНМА" => EntIcon::Building,
        "ЗарплатаИКадры" => EntIcon::Wallet,
        "Операции" => EntIcon::List,
        "Отчеты" => EntIcon::Chart,
        "Справочники" => EntIcon::Book,
        "Администрирование" => EntIcon::Gear,
        _ => EntIcon::Folder,
    }
}

fn ent_section_icon(p: &egui::Painter, c: egui::Pos2, icon: EntIcon, col: egui::Color32) {
    let s = egui::Stroke::new(1.7, col);
    let line = |a: (f32, f32), b: (f32, f32)| {
        p.line_segment(
            [
                egui::pos2(c.x + a.0, c.y + a.1),
                egui::pos2(c.x + b.0, c.y + b.1),
            ],
            s,
        );
    };
    match icon {
        EntIcon::Home => {
            line((-8.0, -1.0), (0.0, -8.0));
            line((0.0, -8.0), (8.0, -1.0));
            line((-6.0, -1.0), (-6.0, 7.0));
            line((6.0, -1.0), (6.0, 7.0));
            line((-6.0, 7.0), (6.0, 7.0));
            line((-2.0, 7.0), (-2.0, 2.0));
            line((-2.0, 2.0), (2.0, 2.0));
            line((2.0, 2.0), (2.0, 7.0));
        }
        EntIcon::People => {
            p.circle_stroke(egui::pos2(c.x - 3.5, c.y - 4.0), 3.0, s);
            p.circle_stroke(egui::pos2(c.x + 4.5, c.y - 3.0), 2.4, s);
            line((-8.0, 7.0), (-8.0, 3.0));
            line((-8.0, 3.0), (-2.0, 0.5));
            line((-2.0, 0.5), (1.0, 3.0));
            line((1.0, 3.0), (1.0, 7.0));
            line((-8.0, 7.0), (1.0, 7.0));
            line((3.0, 7.0), (3.0, 2.5));
            line((3.0, 2.5), (6.0, 1.0));
            line((6.0, 1.0), (8.5, 3.0));
            line((8.5, 3.0), (8.5, 7.0));
        }
        EntIcon::Bank => {
            line((0.0, -8.0), (-8.0, -3.0));
            line((0.0, -8.0), (8.0, -3.0));
            line((-8.0, -3.0), (8.0, -3.0));
            for dx in [-5.5f32, -2.0, 2.0, 5.5] {
                line((dx, -1.0), (dx, 5.0));
            }
            line((-8.0, 7.0), (8.0, 7.0));
            line((-7.0, 5.0), (7.0, 5.0));
        }
        EntIcon::Cart => {
            line((-8.0, -7.0), (-5.0, -7.0));
            line((-5.0, -7.0), (-3.0, 3.0));
            line((-3.0, 3.0), (6.0, 3.0));
            line((6.0, 3.0), (7.5, -4.0));
            line((7.5, -4.0), (-4.5, -4.0));
            p.circle_stroke(egui::pos2(c.x - 1.5, c.y + 6.0), 1.6, s);
            p.circle_stroke(egui::pos2(c.x + 5.0, c.y + 6.0), 1.6, s);
        }
        EntIcon::Box => {
            line((-8.0, -2.0), (8.0, -2.0));
            line((-6.0, -2.0), (-6.0, 7.0));
            line((6.0, -2.0), (6.0, 7.0));
            line((-6.0, 7.0), (6.0, 7.0));
            line((-8.0, -2.0), (-5.0, -7.0));
            line((8.0, -2.0), (5.0, -7.0));
            line((-5.0, -7.0), (5.0, -7.0));
            line((0.0, -2.0), (0.0, 2.0));
        }
        EntIcon::Gear => {
            p.circle_stroke(c, 3.6, s);
            for i in 0..8 {
                let a = i as f32 * std::f32::consts::TAU / 8.0;
                line(
                    (a.cos() * 5.2, a.sin() * 5.2),
                    (a.cos() * 8.2, a.sin() * 8.2),
                );
            }
        }
        EntIcon::Building => {
            line((-6.0, -8.0), (6.0, -8.0));
            line((6.0, -8.0), (6.0, 8.0));
            line((6.0, 8.0), (-6.0, 8.0));
            line((-6.0, 8.0), (-6.0, -8.0));
            for wy in [-4.5f32, 0.5, 4.5] {
                line((-2.5, wy), (-2.5, wy + 1.8));
                line((2.5, wy), (2.5, wy + 1.8));
            }
        }
        EntIcon::Wallet => {
            line((-8.0, -5.0), (8.0, -5.0));
            line((8.0, -5.0), (8.0, 6.0));
            line((8.0, 6.0), (-8.0, 6.0));
            line((-8.0, 6.0), (-8.0, -5.0));
            line((2.0, -1.0), (8.0, -1.0));
            line((2.0, -1.0), (2.0, 2.0));
            line((2.0, 2.0), (8.0, 2.0));
            p.circle_filled(egui::pos2(c.x + 5.0, c.y + 0.5), 1.0, col);
        }
        EntIcon::List => {
            for dy in [-5.0f32, 0.0, 5.0] {
                p.circle_filled(egui::pos2(c.x - 6.5, c.y + dy), 1.2, col);
                line((-3.0, dy), (8.0, dy));
            }
        }
        EntIcon::Chart => {
            line((-8.0, 7.0), (8.0, 7.0));
            p.rect_filled(
                egui::Rect::from_min_size(egui::pos2(c.x - 6.0, c.y + 2.0), egui::vec2(3.5, 5.0)),
                0.0,
                col,
            );
            p.rect_filled(
                egui::Rect::from_min_size(egui::pos2(c.x - 1.5, c.y - 2.0), egui::vec2(3.5, 9.0)),
                0.0,
                col,
            );
            p.rect_filled(
                egui::Rect::from_min_size(egui::pos2(c.x + 3.0, c.y - 7.0), egui::vec2(3.5, 14.0)),
                0.0,
                col,
            );
        }
        EntIcon::Book => {
            line((-7.5, -7.0), (-1.0, -6.0));
            line((-1.0, -6.0), (-1.0, 7.0));
            line((-1.0, 7.0), (-7.5, 6.0));
            line((-7.5, 6.0), (-7.5, -7.0));
            line((7.5, -7.0), (1.0, -6.0));
            line((1.0, -6.0), (1.0, 7.0));
            line((1.0, 7.0), (7.5, 6.0));
            line((7.5, 6.0), (7.5, -7.0));
        }
        EntIcon::Folder => {
            line((-8.0, -6.0), (-2.0, -6.0));
            line((-2.0, -6.0), (0.0, -4.0));
            line((0.0, -4.0), (8.0, -4.0));
            line((8.0, -4.0), (8.0, 7.0));
            line((8.0, 7.0), (-8.0, 7.0));
            line((-8.0, 7.0), (-8.0, -6.0));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_ent_title_bar(
    p: &egui::Painter,
    ctx: &egui::Context,
    rect: egui::Rect,
    caption: &str,
    pointer: Option<egui::Pos2>,
    clicked: bool,
    active_panel: EntTopPanel,
    icons_enabled: bool,
    maximized: &mut bool,
) -> Option<usize> {
    let (x, y, w) = (rect.left(), rect.top(), rect.width());
    p.rect_filled(
        egui::Rect::from_min_size(rect.min, egui::vec2(w, ENT_TITLE_H)),
        0.0,
        TITLE_FILL,
    );
    p.line_segment(
        [
            egui::pos2(x, y + ENT_TITLE_H),
            egui::pos2(x + w, y + ENT_TITLE_H),
        ],
        egui::Stroke::new(1.0, TITLE_BORDER),
    );
    // 1C logo badge + window caption
    p.circle_filled(
        egui::pos2(x + 20.0, y + ENT_TITLE_H / 2.0),
        9.5,
        egui::Color32::from_rgb(0xC8, 0x23, 0x1E),
    );
    p.text(
        egui::pos2(x + 20.0, y + ENT_TITLE_H / 2.0),
        egui::Align2::CENTER_CENTER,
        "1С",
        egui::FontId::proportional(8.0),
        egui::Color32::WHITE,
    );
    let cap = fit_text(
        p,
        caption,
        egui::FontId::proportional(14.0),
        (w - 590.0).max(80.0),
    );
    text(p, x + 38.0, y + 7.0, &cap, 14.0, egui::Color32::BLACK);
    // title-bar search box
    let title_search = ent_title_search_rect(x, y, w);
    searchbox_title(p, title_search);
    // right-hand icons: ↺ history, ☆ favorites, ☰ menu
    let icon_rects = ent_title_icon_rects(x, y, w);
    let mut clicked_icon = None;
    for (idx, glyph, panel) in [
        (1usize, "↺", EntTopPanel::History),
        (2usize, "☆", EntTopPanel::Favorites),
        (3usize, "☰", EntTopPanel::Menu),
    ] {
        let r = icon_rects[idx];
        let active = match panel {
            EntTopPanel::Menu => matches!(active_panel, EntTopPanel::Menu | EntTopPanel::About),
            other => active_panel == other,
        };
        let hovered = icons_enabled && pointer.map(|pt| r.contains(pt)).unwrap_or(false);
        if active || hovered {
            p.rect_filled(
                r,
                egui::CornerRadius::same(2),
                if active {
                    egui::Color32::from_rgb(0xF1, 0xD8, 0x6A)
                } else {
                    egui::Color32::from_rgba_unmultiplied(0, 0, 0, 18)
                },
            );
        }
        p.text(
            r.center(),
            egui::Align2::CENTER_CENTER,
            glyph,
            egui::FontId::proportional(14.0),
            egui::Color32::BLACK,
        );
        if hovered {
            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            if clicked {
                clicked_icon = Some(idx);
            }
        }
    }
    let btn_min = egui::Rect::from_min_size(
        egui::pos2(x + w - 84.0, y),
        egui::vec2(28.0, ENT_TITLE_H),
    );
    let btn_max = egui::Rect::from_min_size(
        egui::pos2(x + w - 56.0, y),
        egui::vec2(28.0, ENT_TITLE_H),
    );
    let btn_close = egui::Rect::from_min_size(
        egui::pos2(x + w - 28.0, y),
        egui::vec2(28.0, ENT_TITLE_H),
    );
    for (r, glyph) in [(&btn_min, "−"), (&btn_max, "□"), (&btn_close, "✕")] {
        p.text(
            r.center(),
            egui::Align2::CENTER_CENTER,
            glyph,
            egui::FontId::proportional(14.0),
            egui::Color32::BLACK,
        );
    }
    if clicked {
        if let Some(pos) = pointer {
            if btn_close.contains(pos) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else if btn_max.contains(pos) {
                *maximized = !*maximized;
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(*maximized));
            } else if btn_min.contains(pos) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
        }
    }
    clicked_icon
}

/// Clickable geometry of the login dialog rows. The list scrolls so the
/// selected user is always visible.
pub(super) fn ent_login_row_rects(
    dlg: egui::Rect,
    n_users: usize,
    login_sel: usize,
) -> Vec<(usize, egui::Rect)> {
    let n = n_users;
    let vis = n.clamp(1, LOGIN_MAX_ROWS);
    let list = ent_login_list_rect(dlg, vis);
    let first = if n > vis {
        login_sel.saturating_sub(vis - 1).min(n - vis)
    } else {
        0
    };
    let mut rows = Vec::new();
    for vi in 0..vis.min(n) {
        let idx = first + vi;
        let rr = egui::Rect::from_min_size(
            egui::pos2(list.left() + 2.0, list.top() + 2.0 + vi as f32 * LOGIN_ROW_H),
            egui::vec2(list.width() - 4.0, LOGIN_ROW_H),
        );
        rows.push((idx, rr));
    }
    rows
}

/// Which user row was clicked and whether the dialog was confirmed (OK click
/// or double click on a row).
pub(super) fn ent_login_click(
    rect: egui::Rect,
    n_users: usize,
    login_sel: usize,
    pointer: Option<egui::Pos2>,
    clicked: bool,
    dbl_clicked: bool,
) -> (Option<usize>, bool) {
    if !(clicked || dbl_clicked) {
        return (None, false);
    }
    let Some(pos) = pointer else {
        return (None, false);
    };
    let vis = n_users.clamp(1, LOGIN_MAX_ROWS);
    let dlg = ent_login_dialog_rect(rect, n_users);
    let ok = ent_login_ok_rect(dlg, vis);
    let mut row_click = None;
    let mut confirm = false;
    if clicked && ok.contains(pos) {
        confirm = true;
    }
    for (idx, rr) in ent_login_row_rects(dlg, n_users, login_sel) {
        if rr.contains(pos) {
            if clicked || dbl_clicked {
                row_click = Some(idx);
            }
            if dbl_clicked {
                confirm = true;
            }
            break;
        }
    }
    (row_click, confirm)
}

#[allow(clippy::too_many_arguments)]
fn draw_ent_login_dialog(
    p: &egui::Painter,
    ctx: &egui::Context,
    rect: egui::Rect,
    users: &[String],
    login_sel: usize,
    login_error: Option<&str>,
    pointer: Option<egui::Pos2>,
) {
    let n = users.len();
    let vis = n.clamp(1, LOGIN_MAX_ROWS);
    let dlg = ent_login_dialog_rect(rect, n);
    let list = ent_login_list_rect(dlg, vis);
    let ok = ent_login_ok_rect(dlg, vis);
    // dim the main window behind the modal dialog
    p.rect_filled(
        rect,
        0.0,
        egui::Color32::from_rgba_unmultiplied(0, 0, 0, 70),
    );
    p.rect_filled(dlg, 0.0, egui::Color32::from_rgb(0xF7, 0xF7, 0xF7));
    p.rect_stroke(
        dlg,
        0.0,
        egui::Stroke::new(1.0, egui::Color32::from_rgb(0x70, 0x70, 0x70)),
        egui::StrokeKind::Inside,
    );
    let hdr = egui::Rect::from_min_size(dlg.min, egui::vec2(dlg.width(), 30.0));
    p.rect_filled(hdr, 0.0, egui::Color32::from_rgb(0xE3, 0xE3, 0xE3));
    p.line_segment(
        [
            egui::pos2(dlg.left() + 1.0, hdr.bottom()),
            egui::pos2(dlg.right() - 1.0, hdr.bottom()),
        ],
        egui::Stroke::new(1.0, egui::Color32::from_rgb(0xB0, 0xB0, 0xB0)),
    );
    text(
        p,
        dlg.left() + 14.0,
        dlg.top() + 8.0,
        "Выбор пользователя",
        13.0,
        HEAD_COLOR,
    );
    text(
        p,
        dlg.left() + 16.0,
        dlg.top() + 42.0,
        "Выберите пользователя для входа в программу:",
        13.0,
        egui::Color32::from_rgb(0x30, 0x30, 0x30),
    );
    p.rect_filled(list, 0.0, egui::Color32::WHITE);
    p.rect_stroke(
        list,
        0.0,
        egui::Stroke::new(1.0, egui::Color32::from_rgb(0xA6, 0xA6, 0xA6)),
        egui::StrokeKind::Inside,
    );
    if n == 0 {
        text(
            p,
            list.left() + 10.0,
            list.top() + 9.0,
            "Нет доступных пользователей",
            13.0,
            MUTED_TEXT,
        );
    }
    for (idx, rr) in ent_login_row_rects(dlg, n, login_sel) {
        let selected = idx == login_sel;
        let hovered = pointer.map(|pt| rr.contains(pt)).unwrap_or(false);
        if selected {
            p.rect_filled(rr, 0.0, egui::Color32::from_rgb(0x33, 0x99, 0xFF));
        } else if hovered {
            p.rect_filled(rr, 0.0, egui::Color32::from_rgb(0xDD, 0xEB, 0xFA));
        }
        let name = fit_text(
            p,
            &users[idx],
            egui::FontId::proportional(13.0),
            (rr.width() - 12.0).max(20.0),
        );
        text(
            p,
            rr.left() + 8.0,
            rr.top() + 5.0,
            &name,
            13.0,
            if selected {
                egui::Color32::WHITE
            } else {
                egui::Color32::from_rgb(0x20, 0x20, 0x20)
            },
        );
    }
    if let Some(err) = login_error {
        let max_w = (ok.left() - 8.0 - (dlg.left() + 16.0)).max(40.0);
        let shown = fit_text(
            p,
            err,
            egui::FontId::proportional(12.0),
            max_w,
        );
        text(
            p,
            dlg.left() + 16.0,
            ok.top() + 6.0,
            &shown,
            12.0,
            egui::Color32::from_rgb(0xC0, 0x20, 0x20),
        );
    }
    let ok_hover = pointer.map(|pt| ok.contains(pt)).unwrap_or(false);
    p.rect_filled(
        ok,
        egui::CornerRadius::same(2),
        if ok_hover {
            egui::Color32::from_rgb(0xDA, 0xEA, 0xFA)
        } else {
            egui::Color32::from_rgb(0xE8, 0xEE, 0xF5)
        },
    );
    p.rect_stroke(
        ok,
        egui::CornerRadius::same(2),
        egui::Stroke::new(1.0, egui::Color32::from_rgb(0x5B, 0x87, 0xB8)),
        egui::StrokeKind::Inside,
    );
    let gal = p.layout_no_wrap(
        "ОК".to_string(),
        egui::FontId::proportional(13.0),
        egui::Color32::BLACK,
    );
    p.galley(ok.center() - gal.size() / 2.0, gal, egui::Color32::BLACK);
    if pointer
        .map(|pt| ok.contains(pt) || list.contains(pt))
        .unwrap_or(false)
    {
        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
    }
}

fn badge_for_hit(hit: &EntSearchHit) -> (&'static str, egui::Color32) {
    match hit {
        EntSearchHit::Section { .. } => ("Р", egui::Color32::from_rgb(0x4A, 0x6A, 0x94)),
        EntSearchHit::Item { item, .. } => item_badge(item.kind),
    }
}

/// Paint the search dropdown; returns clickable row rectangles.
#[allow(clippy::too_many_arguments)]
fn draw_ent_search_popup(
    p: &egui::Painter,
    ctx: &egui::Context,
    popup: egui::Rect,
    results: &[EntSearchResult],
    sel: usize,
    query_empty: bool,
    pointer: Option<egui::Pos2>,
) -> Vec<egui::Rect> {
    p.rect_filled(popup, 0.0, egui::Color32::WHITE);
    p.rect_stroke(
        popup,
        0.0,
        egui::Stroke::new(1.0, egui::Color32::from_rgb(0x6E, 0x6E, 0x6E)),
        egui::StrokeKind::Inside,
    );
    let cp = p.with_clip_rect(popup.shrink(1.0));
    if results.is_empty() {
        let msg = if query_empty {
            "Введите название объекта или раздела..."
        } else {
            "Ничего не найдено"
        };
        text(&cp, popup.left() + 12.0, popup.top() + 8.0, msg, 13.0, MUTED_TEXT);
        return Vec::new();
    }
    text(
        &cp,
        popup.left() + 8.0,
        popup.top() + 5.0,
        "Результаты поиска",
        12.0,
        MUTED_TEXT,
    );
    p.text(
        egui::pos2(popup.right() - 8.0, popup.top() + 5.0),
        egui::Align2::RIGHT_TOP,
        "↑↓ выбрать · Enter открыть",
        egui::FontId::proportional(11.5),
        egui::Color32::from_rgb(0x8A, 0x8A, 0x8A),
    );
    cp.line_segment(
        [
            egui::pos2(popup.left() + 1.0, popup.top() + 23.5),
            egui::pos2(popup.right() - 1.0, popup.top() + 23.5),
        ],
        egui::Stroke::new(1.0, SEPARATOR),
    );
    let rows = ent_search_row_rects(popup, results.len());
    let mut hovered_any = false;
    let item_font = egui::FontId::proportional(13.0);
    let sub_font = egui::FontId::proportional(11.5);
    for (i, (row, res)) in rows.iter().zip(results.iter()).enumerate() {
        let hovered = pointer.map(|pt| row.contains(pt)).unwrap_or(false);
        if hovered {
            hovered_any = true;
        }
        let selected = i == sel;
        if selected {
            cp.rect_filled(*row, 0.0, egui::Color32::from_rgb(0x33, 0x99, 0xFF));
        } else if hovered {
            cp.rect_filled(*row, 0.0, egui::Color32::from_rgb(0xDD, 0xEB, 0xFA));
        }
        let badge = egui::Rect::from_min_size(
            egui::pos2(row.left() + 6.0, row.top() + 4.0),
            egui::vec2(18.0, 18.0),
        );
        let (letter, color) = badge_for_hit(&res.hit);
        cp.rect_filled(badge, egui::CornerRadius::same(2), color);
        let gal = cp.layout_no_wrap(
            letter.to_string(),
            egui::FontId::proportional(11.0),
            egui::Color32::WHITE,
        );
        cp.galley(badge.center() - gal.size() / 2.0, gal, egui::Color32::WHITE);
        let sub = match &res.section_title {
            Some(st) => format!("{} · {}", res.kind_label, st),
            None => res.kind_label.clone(),
        };
        let sub_max = (row.width() * 0.40).max(40.0);
        let shown_sub = fit_text(&cp, &sub, sub_font.clone(), sub_max);
        let sub_w = cp
            .layout_no_wrap(shown_sub.clone(), sub_font.clone(), egui::Color32::BLACK)
            .size()
            .x;
        let left_x = badge.right() + 8.0;
        let title_max = (row.right() - 8.0 - sub_w - 10.0 - left_x).max(40.0);
        let shown_title = fit_text(&cp, &res.title, item_font.clone(), title_max);
        let fg = if selected {
            egui::Color32::WHITE
        } else {
            egui::Color32::from_rgb(0x1A, 0x1A, 0x1A)
        };
        text(&cp, left_x, row.top() + 5.0, &shown_title, 13.0, fg);
        let sub_fg = if selected {
            egui::Color32::from_rgb(0xE6, 0xF0, 0xFF)
        } else {
            MUTED_TEXT
        };
        cp.text(
            egui::pos2(row.right() - 8.0, row.top() + 7.0),
            egui::Align2::RIGHT_TOP,
            shown_sub,
            sub_font.clone(),
            sub_fg,
        );
    }
    if hovered_any {
        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    rows
}

fn item_badge(kind: EntItemKind) -> (&'static str, egui::Color32) {
    match kind {
        EntItemKind::Catalog => ("С", egui::Color32::from_rgb(0x2E, 0x7D, 0x32)),
        EntItemKind::Document => ("Д", egui::Color32::from_rgb(0x1F, 0x5F, 0xA8)),
        EntItemKind::Register => ("Р", egui::Color32::from_rgb(0x7B, 0x5E, 0xA7)),
        EntItemKind::Report => ("О", egui::Color32::from_rgb(0xB2, 0x6A, 0x00)),
        EntItemKind::DataProcessor => ("Б", egui::Color32::from_rgb(0x00, 0x79, 0x6B)),
    }
}

fn place_badge(place: &EntPlace) -> (&'static str, egui::Color32) {
    match place {
        EntPlace::Section { .. } => ("Р", egui::Color32::from_rgb(0x4A, 0x6A, 0x94)),
        EntPlace::Item { item, .. } => item_badge(item.kind),
    }
}

/// Paint a title-bar popover (favorites, history, ☰ menu or about).
#[allow(clippy::too_many_arguments)]
fn draw_ent_top_panel(
    p: &egui::Painter,
    ctx: &egui::Context,
    popup: egui::Rect,
    kind: EntTopPanel,
    favorites: &[EntPlace],
    history: &[EntPlace],
    row_rects: &[egui::Rect],
    footer: egui::Rect,
    pointer: Option<egui::Pos2>,
) {
    p.rect_filled(popup, 0.0, egui::Color32::WHITE);
    p.rect_stroke(
        popup,
        0.0,
        egui::Stroke::new(1.0, egui::Color32::from_rgb(0x6E, 0x6E, 0x6E)),
        egui::StrokeKind::Inside,
    );
    match kind {
        EntTopPanel::Menu => {
            let items = [
                "Поиск…",
                "Избранное",
                "История",
                "О программе",
                "Сменить пользователя",
                super::settings_window::MENU_LABEL,
            ];
            let mut hovered_any = false;
            for (i, r) in row_rects.iter().enumerate() {
                let hovered = pointer.map(|pt| r.contains(pt)).unwrap_or(false);
                if hovered {
                    hovered_any = true;
                    p.rect_filled(*r, 0.0, egui::Color32::from_rgb(0xDD, 0xEB, 0xFA));
                }
                text(
                    p,
                    r.left() + 10.0,
                    r.top() + 5.0,
                    items.get(i).copied().unwrap_or(""),
                    13.0,
                    egui::Color32::from_rgb(0x1A, 0x1A, 0x1A),
                );
                if i == 0 {
                    p.text(
                        egui::pos2(r.right() - 8.0, r.top() + 7.0),
                        egui::Align2::RIGHT_TOP,
                        "Ctrl+Shift+F",
                        egui::FontId::proportional(11.5),
                        MUTED_TEXT,
                    );
                } else if i == 5 {
                    p.text(
                        egui::pos2(r.right() - 8.0, r.top() + 7.0),
                        egui::Align2::RIGHT_TOP,
                        super::settings_window::SHORTCUT_HINT,
                        egui::FontId::proportional(11.5),
                        MUTED_TEXT,
                    );
                }
            }
            if hovered_any {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            return;
        }
        EntTopPanel::About => {
            text(
                p,
                popup.left() + 14.0,
                popup.top() + 10.0,
                "remove-1c — независимый экспериментальный проект",
                13.0,
                egui::Color32::from_rgb(0x1A, 0x1A, 0x1A),
            );
            let mut y = popup.top() + 38.0;
            for line in [
                "Инструменты для работы с форматами данных,",
                "структурами метаданных и прикладной логикой.",
                "Не является официальным продуктом;",
                "не аффилировано с фирмой «1С».",
            ] {
                text(p, popup.left() + 14.0, y, line, 12.0, MUTED_TEXT);
                y += 19.0;
            }
            return;
        }
        EntTopPanel::Favorites | EntTopPanel::History => {}
        EntTopPanel::None => return,
    }
    let cp = p.with_clip_rect(popup.shrink(1.0));
    let (title, list) = if kind == EntTopPanel::Favorites {
        ("Избранное", favorites)
    } else {
        ("История", history)
    };
    text(
        &cp,
        popup.left() + 12.0,
        popup.top() + 8.0,
        &format!("{} ({})", title, list.len()),
        13.5,
        egui::Color32::from_rgb(0x1A, 0x1A, 0x1A),
    );
    cp.line_segment(
        [
            egui::pos2(popup.left() + 1.0, popup.top() + 31.5),
            egui::pos2(popup.right() - 1.0, popup.top() + 31.5),
        ],
        egui::Stroke::new(1.0, SEPARATOR),
    );
    let mut hovered_control = false;
    if list.is_empty() {
        let msg = if kind == EntTopPanel::Favorites {
            "В избранном пока ничего нет.\nНажмите ☆ рядом с заголовком раздела или списка."
        } else {
            "История посещений пока пуста."
        };
        for (li, line) in msg.lines().enumerate() {
            text(
                &cp,
                popup.left() + 14.0,
                popup.top() + 40.0 + li as f32 * 18.0,
                line,
                12.5,
                MUTED_TEXT,
            );
        }
    } else {
        for (r, place) in row_rects.iter().zip(list.iter().take(10)) {
            let hovered = pointer.map(|pt| r.contains(pt)).unwrap_or(false);
            if hovered {
                hovered_control = true;
                cp.rect_filled(*r, 0.0, egui::Color32::from_rgb(0xDD, 0xEB, 0xFA));
            }
            let badge = egui::Rect::from_min_size(
                egui::pos2(r.left() + 4.0, r.top() + 5.0),
                egui::vec2(18.0, 18.0),
            );
            let (letter, color) = place_badge(place);
            cp.rect_filled(badge, egui::CornerRadius::same(2), color);
            let gal = cp.layout_no_wrap(
                letter.to_string(),
                egui::FontId::proportional(11.0),
                egui::Color32::WHITE,
            );
            cp.galley(badge.center() - gal.size() / 2.0, gal, egui::Color32::WHITE);
            let sub = place.subtitle();
            let sub_max = (r.width() * 0.38).max(40.0);
            let shown_sub = fit_text(&cp, &sub, egui::FontId::proportional(11.0), sub_max);
            let sub_w = cp
                .layout_no_wrap(shown_sub.clone(), egui::FontId::proportional(11.0), egui::Color32::BLACK)
                .size()
                .x;
            let reserve = if kind == EntTopPanel::Favorites { 30.0 } else { 8.0 };
            let title_x = badge.right() + 8.0;
            let title_max = (r.right() - reserve - sub_w - 10.0 - title_x).max(40.0);
            let shown_title = fit_text(&cp, place.title(), egui::FontId::proportional(13.0), title_max);
            text(&cp, title_x, r.top() + 5.0, &shown_title, 13.0, egui::Color32::from_rgb(0x1A, 0x1A, 0x1A));
            cp.text(
                egui::pos2(r.right() - reserve, r.top() + 7.0),
                egui::Align2::RIGHT_TOP,
                shown_sub,
                egui::FontId::proportional(11.0),
                MUTED_TEXT,
            );
            if kind == EntTopPanel::Favorites {
                let remove = ent_top_panel_remove_rect(*r);
                let rh = pointer.map(|pt| remove.contains(pt)).unwrap_or(false);
                if rh {
                    hovered_control = true;
                }
                cp.text(
                    remove.center(),
                    egui::Align2::CENTER_CENTER,
                    "✕",
                    egui::FontId::proportional(11.0),
                    if rh {
                        egui::Color32::from_rgb(0x20, 0x20, 0x20)
                    } else {
                        egui::Color32::from_rgb(0x9A, 0x9A, 0x9A)
                    },
                );
            }
        }
    }
    // footer button: clear list
    let foot_hover = pointer.map(|pt| footer.contains(pt)).unwrap_or(false);
    if foot_hover {
        hovered_control = true;
    }
    p.rect_filled(
        footer,
        egui::CornerRadius::same(2),
        if foot_hover {
            egui::Color32::from_rgb(0xE2, 0xEC, 0xF8)
        } else if list.is_empty() {
            egui::Color32::from_rgb(0xF4, 0xF4, 0xF4)
        } else {
            egui::Color32::from_rgb(0xEF, 0xEF, 0xEF)
        },
    );
    p.rect_stroke(
        footer,
        egui::CornerRadius::same(2),
        egui::Stroke::new(1.0, egui::Color32::from_rgb(0xB0, 0xB0, 0xB0)),
        egui::StrokeKind::Inside,
    );
    let foot_label = if kind == EntTopPanel::Favorites {
        "Очистить избранное"
    } else {
        "Очистить историю"
    };
    let foot_col = if list.is_empty() {
        egui::Color32::from_rgb(0xA0, 0xA0, 0xA0)
    } else {
        egui::Color32::from_rgb(0x30, 0x30, 0x30)
    };
    let gal = p.layout_no_wrap(foot_label.to_string(), egui::FontId::proportional(12.5), foot_col);
    p.galley(footer.center() - gal.size() / 2.0, gal, foot_col);
    if hovered_control {
        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
    }
}

impl App {
    pub(super) fn set_ent_session_date(&mut self, user: &str) {
        let (yy, mm, dd) = today_ymd();
        let date = format!("{:04}{:02}{:02}120000", yy, mm, dd);
        self.session
            .db
            .set_session_context(user.to_string(), date);
    }

    #[allow(dead_code)]
    pub(super) fn set_ent_session_user(&mut self, user: &str) {
        // Never overwrite the canonical authenticated name with an alias.
        let canonical = self
            .session
            .current_user()
            .map(str::to_string)
            .unwrap_or_else(|| user.to_string());
        self.set_ent_session_date(&canonical);
    }

    /// Authenticate `user` through the session and complete the shell login
    /// (canonical name, cleared error, session date/context and user places).
    pub(super) fn ent_login_shell_user(&mut self, user: &str, sel: Option<usize>) -> bool {
        match self.session.login(user) {
            Ok(()) => {
                let canonical = self
                    .session
                    .current_user()
                    .unwrap_or(user)
                    .to_string();
                if let Some(shell) = self.enterprise_shell.as_mut() {
                    shell.user = Some(canonical.clone());
                    shell.login_error = None;
                    if let Some(i) = sel {
                        shell.login_sel = i;
                    }
                }
                self.ent_login_user(&canonical);
                true
            }
            Err(_) => {
                let message = ent_login_error_message(&self.session.db, user);
                if let Some(shell) = self.enterprise_shell.as_mut() {
                    shell.user = None;
                    shell.login_error = Some(message);
                    if let Some(i) = sel {
                        shell.login_sel = i;
                    }
                }
                false
            }
        }
    }

    /// Log in the selected user of the shell's user list.
    pub(super) fn confirm_ent_login(&mut self, idx: usize) {
        let selected = {
            let Some(shell) = self.enterprise_shell.as_mut() else {
                return;
            };
            if shell.users.is_empty() {
                shell.user = None;
                shell.login_error = Some("Нет доступных пользователей для входа".to_string());
                return;
            }
            let i = idx.min(shell.users.len() - 1);
            shell.login_sel = i;
            (shell.users[i].clone(), i)
        };
        self.ent_login_shell_user(&selected.0, Some(selected.1));
    }

    /// «Сменить пользователя»: persist the current user's favorites/history,
    /// log out of the session and reopen the modal user-selection dialog.
    pub(super) fn ent_switch_user(&mut self) {
        self.save_enterprise_places();
        self.session.logout();
        let users = enterprise_users(&self.session.db);
        if let Some(shell) = self.enterprise_shell.as_mut() {
            shell.user = None;
            shell.page = None;
            shell.active = 0;
            shell.scroll = 0.0;
            shell.users = users;
            shell.login_sel = 0;
            shell.login_error = None;
            shell.top_panel = EntTopPanel::None;
            shell.search_open = false;
            shell.search_query.clear();
            shell.search_sel = 0;
            shell.search_focus = false;
            shell.favorites.clear();
            shell.history.clear();
        }
        self.close_ent_screen();
    }

    #[allow(dead_code)]
    pub(super) fn ent_logout(&mut self) {
        self.ent_switch_user();
    }

    /// Add or remove a place in the logged-in user's favorites and persist
    /// the change. Returns true when the place was added.
    pub(super) fn ent_toggle_favorite(&mut self, place: EntPlace) -> bool {
        let Some(shell) = self.enterprise_shell.as_mut() else {
            return false;
        };
        let added = toggle_favorite(&mut shell.favorites, place);
        self.save_enterprise_places();
        added
    }

    /// Remove one favorites row (✕ in the popover) and persist the change.
    /// Out-of-range indices are ignored.
    pub(super) fn ent_remove_favorite(&mut self, idx: usize) {
        let Some(shell) = self.enterprise_shell.as_mut() else {
            return;
        };
        if idx >= shell.favorites.len() {
            return;
        }
        shell.favorites.remove(idx);
        self.save_enterprise_places();
    }

    /// «Очистить избранное»: empty the favorites list and persist it.
    pub(super) fn ent_clear_favorites(&mut self) {
        let Some(shell) = self.enterprise_shell.as_mut() else {
            return;
        };
        if shell.favorites.is_empty() {
            return;
        }
        shell.favorites.clear();
        self.save_enterprise_places();
    }

    /// «Очистить историю»: empty the history list and persist it.
    pub(super) fn ent_clear_history(&mut self) {
        let Some(shell) = self.enterprise_shell.as_mut() else {
            return;
        };
        if shell.history.is_empty() {
            return;
        }
        shell.history.clear();
        self.save_enterprise_places();
    }

    /// Clear any open enterprise form/list and return the session home.
    pub(super) fn close_ent_screen(&mut self) {
        self.session.go_home();
        self.register_list = None;
        self.editing = false;
        self.picker_open = false;
        self.close_confirm = false;
        self.del_confirm = false;
        self.field_focus = 0;
        self.field_buf.clear();
        self.calendar_open = false;
        self.cal_year_list = false;
        self.doc_dirty = false;
        self.doc_filter_menu = false;
        self.menu = None;
        self.doc_search_focus = false;
        self.tab_search_focus = false;
    }

    /// Select a section of the enterprise panel (0 = «Главное»), closing any
    /// open list/item form and returning the page to its top, without adding
    /// a history entry.
    pub(super) fn ent_activate_section_silent(&mut self, idx: usize) {
        {
            let Some(shell) = self.enterprise_shell.as_mut() else {
                return;
            };
            if idx >= shell.sections.len() {
                return;
            }
            shell.active = idx;
            shell.page = None;
            shell.scroll = 0.0;
            shell.top_panel = EntTopPanel::None;
        }
        self.close_ent_screen();
    }

    /// Select a section of the enterprise panel, closing any open list/item
    /// form and remembering the section in history (except «Главное»).
    pub(super) fn ent_activate_section(&mut self, idx: usize) {
        let place = {
            let Some(shell) = self.enterprise_shell.as_ref() else {
                return;
            };
            let Some(sec) = shell.sections.get(idx) else {
                return;
            };
            if sec.home {
                None
            } else {
                Some(EntPlace::Section {
                    id: sec.id.clone(),
                    title: sec.title.clone(),
                })
            }
        };
        self.ent_activate_section_silent(idx);
        if let (Some(place), Some(shell)) = (place, self.enterprise_shell.as_mut()) {
            push_history(&mut shell.history, place);
        }
        self.save_enterprise_places();
    }

    fn ent_record_item_history(&mut self, item: &EntItem) {
        let mut recorded = false;
        if let Some(shell) = self.enterprise_shell.as_mut() {
            let (section_id, section_title) = shell
                .sections
                .iter()
                .find(|s| {
                    !s.home
                        && s.groups.iter().any(|g| {
                            g.items
                                .iter()
                                .any(|i| i.name == item.name && i.kind == item.kind)
                        })
                })
                .map(|s| (Some(s.id.clone()), Some(s.title.clone())))
                .unwrap_or((None, None));
            push_history(
                &mut shell.history,
                EntPlace::Item {
                    item: item.clone(),
                    section_id,
                    section_title,
                },
            );
            recorded = true;
        }
        if recorded {
            self.save_enterprise_places();
        }
    }

    pub(super) fn close_ent_top_panel(&mut self) {
        if let Some(shell) = self.enterprise_shell.as_mut() {
            shell.top_panel = EntTopPanel::None;
        }
    }

    /// Navigate to a place from favorites or history.
    pub(super) fn ent_apply_place(&mut self, place: &EntPlace) {
        self.close_ent_search();
        self.close_ent_top_panel();
        match place {
            EntPlace::Section { id, .. } => {
                if let Some(idx) = self
                    .enterprise_shell
                    .as_ref()
                    .and_then(|s| s.sections.iter().position(|sec| &sec.id == id))
                {
                    self.ent_activate_section(idx);
                }
            }
            EntPlace::Item {
                item, section_id, ..
            } => {
                if let Some(sec_id) = section_id {
                    if let Some(idx) = self
                        .enterprise_shell
                        .as_ref()
                        .and_then(|s| s.sections.iter().position(|sec| &sec.id == sec_id))
                    {
                        self.ent_activate_section_silent(idx);
                    }
                } else if let Some(shell) = self.enterprise_shell.as_mut() {
                    shell.page = None;
                    shell.scroll = 0.0;
                }
                self.ent_open_item(item);
            }
        }
    }

    /// Open a link of a start/section page: catalog/document/register links
    /// open the existing list screens; report/data-processor links open their
    /// information page inside the shell. The opened object is remembered in
    /// history.
    pub(super) fn ent_open_item(&mut self, item: &EntItem) {
        if self.deny_right(&item.name, Right::Read, None) {
            return;
        }
        self.ent_record_item_history(item);
        match item.kind {
            EntItemKind::Catalog | EntItemKind::Document | EntItemKind::Register => {
                let kind = match item.kind {
                    EntItemKind::Catalog => EnterpriseObjectKind::Catalog,
                    EntItemKind::Document => EnterpriseObjectKind::Document,
                    _ => EnterpriseObjectKind::Register,
                };
                let cmd = EnterpriseCommand {
                    name: item.name.clone(),
                    title: item.title.clone(),
                    kind,
                };
                self.open_enterprise_object(&cmd);
            }
            EntItemKind::Report | EntItemKind::DataProcessor => {
                let section_title = self
                    .enterprise_shell
                    .as_ref()
                    .and_then(|s| s.sections.get(s.active))
                    .map(|s| s.title.clone())
                    .unwrap_or_default();
                if let Some(shell) = self.enterprise_shell.as_mut() {
                    shell.page = Some(EntObjectPage {
                        name: item.name.clone(),
                        title: item.title.clone(),
                        kind: item.kind,
                        section_title,
                        selected_form: None,
                    });
                    shell.scroll = 0.0;
                }
            }
        }
    }

    /// Build the data-driven enterprise shell for the current session, or
    /// leave it absent for configurations without subsystem metadata.
    pub(super) fn reset_enterprise_shell(&mut self) {
        self.enterprise_shell = None;
        self.ent_home_cache.invalidate();
        self.ent_page_cache.invalidate();
        self.ent_search_cache.invalidate();
        self.ent_sections_epoch = self.ent_sections_epoch.wrapping_add(1);
        if self.mode_designer {
            return;
        }
        let sections = build_ent_sections(&self.session.db.config);
        if sections.is_empty() {
            return;
        }
        let users = enterprise_users(&self.session.db);
        let modeled_users = self.session.db.rights().has_users();
        let mut shell = EntShell {
            sections,
            users,
            user: None,
            login_sel: 0,
            login_error: None,
            active: 0,
            scroll: 0.0,
            page: None,
            search_open: false,
            search_query: String::new(),
            search_sel: 0,
            search_focus: false,
            favorites: Vec::new(),
            history: Vec::new(),
            top_panel: EntTopPanel::None,
            report_form: None,
        };
        // Automation hooks (screenshots / live checks): preselect a user and
        // optionally open a section on start; unset in normal use.
        let mut auto_user: Option<String> = None;
        if let Ok(raw) = std::env::var("REMOVE1C_GUI_USER") {
            let user = raw.trim();
            if !user.is_empty() {
                if modeled_users {
                    // Only enabled modeled users may log in; do not append
                    // unknown names to the list.
                    if let Some(pos) = shell
                        .users
                        .iter()
                        .position(|u| u.eq_ignore_ascii_case(user))
                    {
                        shell.login_sel = pos;
                        auto_user = Some(shell.users[pos].clone());
                    } else {
                        shell.login_error =
                            Some(ent_login_error_message(&self.session.db, user));
                    }
                } else if let Some(pos) = shell.users.iter().position(|u| u == user) {
                    shell.login_sel = pos;
                    auto_user = Some(shell.users[pos].clone());
                } else {
                    shell.users.push(user.to_string());
                    shell.login_sel = shell.users.len() - 1;
                    auto_user = Some(shell.users[shell.login_sel].clone());
                }
            }
        }
        if let Ok(raw) = std::env::var("REMOVE1C_GUI_SECTION") {
            let q = raw.trim().to_lowercase();
            if !q.is_empty() {
                if let Some(pos) = shell.sections.iter().position(|s| {
                    s.id.to_lowercase() == q || s.title.to_lowercase() == q
                }) {
                    shell.active = pos;
                }
            }
        }
        self.enterprise_shell = Some(shell);
        if let Some(user) = auto_user {
            self.ent_login_shell_user(&user, None);
        }
    }

    /// Open the title-bar search popup (clears any previous query).
    pub(super) fn ent_open_search(&mut self) {
        if let Some(shell) = self.enterprise_shell.as_mut() {
            shell.top_panel = EntTopPanel::None;
            shell.search_open = true;
            shell.search_query.clear();
            shell.search_sel = 0;
            shell.search_focus = true;
        }
    }

    pub(super) fn close_ent_search(&mut self) {
        if let Some(shell) = self.enterprise_shell.as_mut() {
            shell.search_open = false;
            shell.search_query.clear();
            shell.search_sel = 0;
            shell.search_focus = false;
        }
    }

    /// Current search dropdown rows (empty when search is closed/empty).
    /// Cached per shell/section epoch + query so repaints while the dropdown
    /// is open do not rescan all configuration objects.
    pub(super) fn ent_search_results_cached(&mut self) -> Vec<EntSearchResult> {
        let (epoch, sections_len, query, shell_ref_ok) = match self.enterprise_shell.as_ref() {
            Some(shell) if shell.search_open => (
                self.ent_sections_epoch,
                shell.sections.len(),
                shell.search_query.clone(),
                true,
            ),
            _ => (0, 0, String::new(), false),
        };
        if !shell_ref_ok {
            return Vec::new();
        }
        let key = (epoch, sections_len, query);
        let shell = self.enterprise_shell.as_ref().expect("checked above");
        let config = &self.session.db.config;
        let cached = self.ent_search_cache.get_or_build(key, || {
            ent_search(shell, config, &shell.search_query, SEARCH_LIMIT)
        });
        (*cached).clone()
    }

    #[allow(dead_code)]
    pub(super) fn ent_search_results(&self) -> Vec<EntSearchResult> {
        match self.enterprise_shell.as_ref() {
            Some(shell) if shell.search_open => {
                ent_search(shell, &self.session.db.config, &shell.search_query, SEARCH_LIMIT)
            }
            _ => Vec::new(),
        }
    }

    /// Activate the highlighted search result (Enter). Returns false when
    /// there is no result to open (search stays open).
    pub(super) fn ent_submit_search(&mut self) -> bool {
        let results = self.ent_search_results_cached();
        let sel = self
            .enterprise_shell
            .as_ref()
            .map(|s| s.search_sel)
            .unwrap_or(0);
        let Some(hit) = results.get(sel).map(|r| r.hit.clone()) else {
            return false;
        };
        self.close_ent_search();
        self.ent_apply_search_hit(hit);
        true
    }

    /// Open a search hit: sections switch the active section, objects open
    /// their catalog/document/register screen or report/processor page inside
    /// the section they belong to.
    pub(super) fn ent_apply_search_hit(&mut self, hit: EntSearchHit) {
        match hit {
            EntSearchHit::Section { index } => self.ent_activate_section(index),
            EntSearchHit::Item { item, section } => {
                if let Some(idx) = section {
                    self.ent_activate_section_silent(idx);
                } else if let Some(shell) = self.enterprise_shell.as_mut() {
                    shell.page = None;
                    shell.scroll = 0.0;
                }
                self.ent_open_item(&item);
            }
        }
    }

    /// Keys of the title-bar search: Ctrl+Shift+F opens it; while open ↑/↓
    /// move the highlight, Enter opens, Esc closes (and the keys are consumed
    /// so the text field does not also handle them). Returns true while the
    /// search overlay owns the keyboard so other enterprise shortcuts pause.
    pub(super) fn handle_ent_search_keys(&mut self, ctx: &egui::Context) -> bool {
        let Some((logged, open)) = self
            .enterprise_shell
            .as_ref()
            .map(|s| (s.user.is_some(), s.search_open))
        else {
            return false;
        };
        if !logged {
            return false;
        }
        // Popovers (favorites/history/menu/about): Esc or Ctrl+Shift+F close
        // them; other keys are swallowed while one is open.
        let top_panel = self
            .enterprise_shell
            .as_ref()
            .map(|s| s.top_panel)
            .unwrap_or(EntTopPanel::None);
        if !open && top_panel != EntTopPanel::None {
            let events = ctx.input(|i| i.events.clone());
            let esc = events.iter().any(|ev| {
                matches!(
                    ev,
                    egui::Event::Key {
                        key: egui::Key::Escape,
                        pressed: true,
                        ..
                    }
                )
            });
            if esc {
                ctx.input_mut(|i| {
                    i.events.retain(|ev| {
                        !matches!(
                            ev,
                            egui::Event::Key {
                                key: egui::Key::Escape,
                                pressed: true,
                                ..
                            }
                        )
                    });
                });
                self.close_ent_top_panel();
                return true;
            }
            if events.iter().any(ent_search_shortcut) {
                self.close_ent_top_panel();
            } else {
                return true;
            }
        }
        if !open {
            if self.menu.is_some() || self.doc_filter_menu {
                return false;
            }
            let shortcut = ctx.input(|i| {
                i.events.iter().any(ent_search_shortcut)
            });
            if !shortcut {
                return false;
            }
            self.ent_open_search();
            ctx.input_mut(|i| {
                i.events.retain(|ev| !ent_search_shortcut(ev));
            });
        }
        let events = ctx.input(|i| i.events.clone());
        let mut nav: Option<egui::Key> = None;
        for ev in &events {
            if let egui::Event::Key {
                key,
                pressed: true,
                ..
            } = ev
            {
                if matches!(
                    key,
                    egui::Key::ArrowUp
                        | egui::Key::ArrowDown
                        | egui::Key::Enter
                        | egui::Key::Escape
                ) {
                    nav = Some(*key);
                    break;
                }
            }
        }
        if nav.is_some() {
            ctx.input_mut(|i| {
                i.events.retain(|ev| {
                    !matches!(
                        ev,
                        egui::Event::Key {
                            key: k,
                            pressed: true,
                            ..
                        } if matches!(
                            k,
                            egui::Key::ArrowUp
                                | egui::Key::ArrowDown
                                | egui::Key::Enter
                                | egui::Key::Escape
                        )
                    )
                });
            });
        }
        let results = self.ent_search_results_cached();
        match nav {
            Some(egui::Key::Escape) => self.close_ent_search(),
            Some(egui::Key::ArrowDown) => {
                if let Some(shell) = self.enterprise_shell.as_mut() {
                    if !results.is_empty() {
                        shell.search_sel = (shell.search_sel + 1) % results.len();
                    }
                }
            }
            Some(egui::Key::ArrowUp) => {
                if let Some(shell) = self.enterprise_shell.as_mut() {
                    if !results.is_empty() {
                        shell.search_sel = (shell.search_sel + results.len() - 1) % results.len();
                    }
                }
            }
            Some(egui::Key::Enter) => {
                let _ = self.ent_submit_search();
            }
            _ => {}
        }
        true
    }

    /// Handle login-dialog keys (Up/Down select, Enter confirm). Returns true
    /// while the dialog is modal so other enterprise keys are swallowed.
    pub(super) fn handle_ent_login_keys(&mut self, ctx: &egui::Context) -> bool {
        let mut chosen: Option<usize> = None;
        {
            let Some(shell) = self.enterprise_shell.as_mut() else {
                return false;
            };
            if shell.user.is_some() {
                return false;
            }
            let events = ctx.input(|i| i.events.clone());
            for ev in events {
                match ev {
                    egui::Event::Key {
                        key: egui::Key::ArrowUp,
                        pressed: true,
                        ..
                    } => {
                        let next = shell.login_sel.saturating_sub(1);
                        if next != shell.login_sel {
                            shell.login_sel = next;
                            shell.login_error = None;
                        }
                    }
                    egui::Event::Key {
                        key: egui::Key::ArrowDown,
                        pressed: true,
                        ..
                    } => {
                        if shell.login_sel + 1 < shell.users.len() {
                            shell.login_sel += 1;
                            shell.login_error = None;
                        }
                    }
                    egui::Event::Key {
                        key: egui::Key::Enter,
                        pressed: true,
                        ..
                    } => {
                        chosen = Some(shell.login_sel);
                    }
                    _ => {}
                }
            }
        }
        if let Some(idx) = chosen {
            self.confirm_ent_login(idx);
        }
        true
    }

    /// Enterprise shell frame: title bar, section panel, start/section pages
    /// or embedded list/item screens, and the modal user-selection dialog.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_enterprise_shell(
        &mut self,
        p: &egui::Painter,
        rect: egui::Rect,
        ctx: &egui::Context,
        pointer: Option<egui::Pos2>,
        clicked: bool,
        dbl_clicked: bool,
        now: f64,
    ) {
        let Some(mut shell) = self.enterprise_shell.take() else {
            return;
        };
        self.enterprise_shell_drawing = true;
        let (x, y, w, bottom) = (rect.left(), rect.top(), rect.width(), rect.bottom());
        let panel_rect = egui::Rect::from_min_max(
            egui::pos2(x, y + ENT_TITLE_H),
            egui::pos2(x + ENT_PANEL_W, bottom),
        );
        let content_rect = egui::Rect::from_min_max(
            egui::pos2(x + ENT_PANEL_W, y + ENT_TITLE_H),
            egui::pos2(x + w, bottom),
        );
        let modal_login = shell.user.is_none();
        let (cfg_name, cfg_syn) = {
            let c = &self.session.db.config;
            (c.name.clone(), c.synonym.clone())
        };
        let cfg_title = display_title(&cfg_syn, &cfg_name);
        let caption = format!("{} — remove-1c", cfg_title);
        let mut maximized = self.maximized;
        let icon_click = draw_ent_title_bar(
            p,
            ctx,
            rect,
            &caption,
            pointer,
            clicked,
            shell.top_panel,
            !modal_login,
            &mut maximized,
        );
        self.maximized = maximized;
        if let Some(idx) = icon_click {
            // Icons replace any open search box with the chosen popover.
            if shell.search_open {
                shell.search_open = false;
                shell.search_query.clear();
                shell.search_sel = 0;
                shell.search_focus = false;
            }
            shell.top_panel = match idx {
                1 if shell.top_panel == EntTopPanel::History => EntTopPanel::None,
                1 => EntTopPanel::History,
                2 if shell.top_panel == EntTopPanel::Favorites => EntTopPanel::None,
                2 => EntTopPanel::Favorites,
                3 if matches!(shell.top_panel, EntTopPanel::Menu | EntTopPanel::About) => {
                    EntTopPanel::None
                }
                3 => EntTopPanel::Menu,
                _ => shell.top_panel,
            };
        }

        // ---- title-bar search box: click opens/focuses the search ---------
        let title_search = ent_title_search_rect(x, y, w);
        if clicked
            && !modal_login
            && pointer
                .map(|pt| title_search.contains(pt))
                .unwrap_or(false)
        {
            shell.top_panel = EntTopPanel::None;
            if shell.search_open {
                let clear = ent_search_clear_rect(title_search);
                if !shell.search_query.is_empty()
                    && pointer.map(|pt| clear.contains(pt)).unwrap_or(false)
                {
                    shell.search_query.clear();
                }
                shell.search_focus = true;
                shell.search_sel = 0;
            } else {
                shell.search_open = true;
                shell.search_focus = true;
                shell.search_query.clear();
                shell.search_sel = 0;
            }
        }

        // ---- left section panel -------------------------------------------
        p.rect_filled(panel_rect, 0.0, PANEL_BG);
        p.line_segment(
            [
                egui::pos2(panel_rect.right() - 0.5, panel_rect.top()),
                egui::pos2(panel_rect.right() - 0.5, bottom),
            ],
            egui::Stroke::new(1.0, PANEL_BORDER),
        );
        let mut panel_click: Option<usize> = None;
        let mut hovered_section: Option<usize> = None;
        for (i, sec) in shell.sections.iter().enumerate() {
            let ry = panel_rect.top() + 8.0 + i as f32 * ENT_ROW_H;
            if ry + ENT_ROW_H > bottom {
                break;
            }
            let rr = egui::Rect::from_min_size(
                egui::pos2(panel_rect.left(), ry),
                egui::vec2(panel_rect.width() - 1.0, ENT_ROW_H),
            );
            let active = i == shell.active;
            let hovered = !modal_login
                && !shell.search_open
                && shell.top_panel == EntTopPanel::None
                && pointer.map(|pt| rr.contains(pt)).unwrap_or(false);
            if hovered {
                hovered_section = Some(i);
            }
            if active {
                p.rect_filled(rr, 0.0, PANEL_ACTIVE);
                p.rect_filled(
                    egui::Rect::from_min_size(rr.min, egui::vec2(3.0, rr.height())),
                    0.0,
                    PANEL_ACCENT,
                );
            } else if hovered {
                p.rect_filled(rr, 0.0, PANEL_HOVER);
            }
            let icon_col = if active {
                PANEL_ACCENT
            } else {
                egui::Color32::from_rgb(0x6A, 0x7C, 0x92)
            };
            ent_section_icon(
                p,
                egui::pos2(rr.left() + 24.0, rr.center().y),
                section_icon(&sec.id),
                icon_col,
            );
            let text_col = if active {
                egui::Color32::from_rgb(0x10, 0x2C, 0x52)
            } else {
                egui::Color32::from_rgb(0x22, 0x22, 0x22)
            };
            let label = fit_text(
                p,
                &sec.title,
                egui::FontId::proportional(14.0),
                (rr.width() - 46.0).max(20.0),
            );
            text(p, rr.left() + 44.0, rr.top() + 10.0, &label, 14.0, text_col);
            if clicked
                && !modal_login
                && !shell.search_open
                && shell.top_panel == EntTopPanel::None
                && shell.report_form.is_none()
                && pointer.map(|pt| rr.contains(pt)).unwrap_or(false)
            {
                panel_click = Some(i);
            }
        }
        if hovered_section.is_some() {
            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
        }

        // ---- content: open form/list screen or a shell page ----------------
        let has_screen = self.register_list.is_some()
            || self.session.item.is_some()
            || self.current_list_object().is_some();
        let content_clicked = clicked
            && !modal_login
            && !shell.search_open
            && shell.top_panel == EntTopPanel::None
            && panel_click.is_none()
            && pointer
                .map(|pt| content_rect.contains(pt))
                .unwrap_or(false);
        let search_results = if shell.search_open && !modal_login {
            let key = (
                self.ent_sections_epoch,
                shell.sections.len(),
                shell.search_query.clone(),
            );
            let config = &self.session.db.config;
            let shell_for_search = &shell;
            let cached = self.ent_search_cache.get_or_build(key, || {
                ent_search(shell_for_search, config, &shell.search_query, SEARCH_LIMIT)
            });
            (*cached).clone()
        } else {
            Vec::new()
        };
        if !search_results.is_empty() {
            shell.search_sel = shell.search_sel.min(search_results.len() - 1);
        } else {
            shell.search_sel = 0;
        }
        let mut pending_item: Option<EntItem> = None;
        let mut pending_search: Option<EntSearchHit> = None;
        let mut pending_place: Option<EntPlace> = None;
        let mut pending_places: Option<EntPlaceAction> = None;
        let mut pending_back = false;
        let mut pending_switch_user = false;
        let mut confirmed_user: Option<String> = None;
        p.rect_filled(content_rect, 0.0, PAGE_BG);
        if has_screen {
            let base = egui::pos2(content_rect.left(), content_rect.top() - CONTENT_Y);
            self.draw_enterprise_screens(
                p,
                base,
                content_rect.width(),
                bottom,
                pointer,
                content_clicked,
                dbl_clicked,
                now,
            );
        } else {
            p.rect_filled(content_rect, 0.0, PAGE_BG);
            let over_content = !modal_login
                && !shell.search_open
                && shell.top_panel == EntTopPanel::None
                && pointer
                    .map(|pt| content_rect.contains(pt))
                    .unwrap_or(false);
            let wheel = if over_content {
                ctx.input(|i| i.smooth_scroll_delta.y)
            } else {
                0.0
            };
            if shell.active == 0 {
                // «Начальная страница»
                text(
                    p,
                    content_rect.left() + SIDE_PAD,
                    content_rect.top() + 20.0,
                    "Начальная страница",
                    22.0,
                    HEAD_COLOR,
                );
                let user = shell.user.clone().unwrap_or_default();
                text(
                    p,
                    content_rect.left() + SIDE_PAD,
                    content_rect.top() + 60.0,
                    &fit_text(
                        p,
                        &cfg_title,
                        egui::FontId::proportional(14.0),
                        (content_rect.width() - 2.0 * SIDE_PAD).max(120.0),
                    ),
                    14.0,
                    egui::Color32::from_rgb(0x33, 0x33, 0x33),
                );
                if !user.is_empty() {
                    text(
                        p,
                        content_rect.left() + SIDE_PAD,
                        content_rect.top() + 82.0,
                        &format!("Пользователь: {}", user),
                        13.0,
                        MUTED_TEXT,
                    );
                }
                let (yy, mm, dd) = today_ymd();
                p.text(
                    egui::pos2(content_rect.right() - SIDE_PAD, content_rect.top() + 62.0),
                    egui::Align2::RIGHT_TOP,
                    format!("{:02}.{:02}.{:04}", dd, mm, yy),
                    egui::FontId::proportional(13.0),
                    MUTED_TEXT,
                );
                p.line_segment(
                    [
                        egui::pos2(content_rect.left() + SIDE_PAD, content_rect.top() + 108.0),
                        egui::pos2(content_rect.right() - SIDE_PAD, content_rect.top() + 108.0),
                    ],
                    egui::Stroke::new(1.0, SEPARATOR),
                );
                let body = egui::Rect::from_min_max(
                    egui::pos2(content_rect.left(), content_rect.top() + 118.0),
                    egui::pos2(content_rect.right(), bottom),
                );
                let db = &self.session.db;
                let sig = home_blocks_signature(db, &shell.sections);
                let blocks_rc = self
                    .ent_home_cache
                    .get_or_build(sig, || home_blocks(db, &shell.sections));
                let blocks = &*blocks_rc;
                if blocks.is_empty() {
                    text(
                        p,
                        body.left() + SIDE_PAD,
                        body.top() + 8.0,
                        "В конфигурации нет объектов для отображения.",
                        14.0,
                        MUTED_TEXT,
                    );
                } else {
                    let lay_w = (body.width() - 2.0 * SIDE_PAD).max(120.0);
                    let lay_h = (body.height() - 8.0).max(80.0);
                    let layout = layout_ent_blocks(&blocks, body.left() + SIDE_PAD, lay_w, lay_h);
                    let max_scroll = (layout.content_h - lay_h).max(0.0);
                    if wheel != 0.0 {
                        shell.scroll = (shell.scroll - wheel).clamp(0.0, max_scroll);
                    } else {
                        shell.scroll = shell.scroll.clamp(0.0, max_scroll);
                    }
                    let hits = paint_ent_page(
                        p,
                        ctx,
                        body,
                        &blocks,
                        &layout,
                        shell.scroll,
                        pointer,
                        !modal_login && !shell.search_open && shell.top_panel == EntTopPanel::None,
                    );
                    if content_clicked {
                        if let Some(pos) = pointer {
                            if let Some((_, item)) = hits.iter().find(|(r, _)| r.contains(pos)) {
                                pending_item = Some(item.clone());
                            }
                        }
                    }
                }
            } else if let Some(page) = shell.page.clone() {
                let page_name = page.name.clone();
                let page_cache = {
                    let db = &self.session.db;
                    self.ent_page_cache
                        .get_or_build(page_name, || build_ent_page_cache(db, &page.name))
                };
                let page_forms = &page_cache.forms;
                let obj_module = page_cache.module.as_str();
                let obj_procedures = &page_cache.procedures;
                text(
                    p,
                    content_rect.left() + SIDE_PAD,
                    content_rect.top() + 20.0,
                    &fit_text(
                        p,
                        &page.title,
                        egui::FontId::proportional(22.0),
                        (content_rect.width() - 2.0 * SIDE_PAD).max(120.0),
                    ),
                    22.0,
                    HEAD_COLOR,
                );
                let back_label = format!("← Назад в раздел «{}»", page.section_title);
                let back_rect = egui::Rect::from_min_size(
                    egui::pos2(content_rect.left() + SIDE_PAD, content_rect.top() + 58.0),
                    egui::vec2(
                        (back_label.chars().count() as f32 * 7.0 + 8.0).max(120.0),
                        22.0,
                    ),
                );
                let back_hover = !modal_login
                    && !shell.search_open
                    && shell.top_panel == EntTopPanel::None
                    && shell.report_form.is_none()
                    && pointer.map(|pt| back_rect.contains(pt)).unwrap_or(false);
                text(
                    p,
                    back_rect.left(),
                    back_rect.top() + 2.0,
                    &back_label,
                    13.5,
                    if back_hover { LINK_HOVER } else { LINK_COLOR },
                );
                if back_hover {
                    ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                    if content_clicked {
                        pending_back = true;
                    }
                }
                p.line_segment(
                    [
                        egui::pos2(content_rect.left() + SIDE_PAD, content_rect.top() + 92.0),
                        egui::pos2(content_rect.right() - SIDE_PAD, content_rect.top() + 92.0),
                    ],
                    egui::Stroke::new(1.0, SEPARATOR),
                );
                let body = egui::Rect::from_min_max(
                    egui::pos2(content_rect.left() + SIDE_PAD, content_rect.top() + 104.0),
                    egui::pos2(content_rect.right() - SIDE_PAD, bottom - 12.0),
                );
                let selected_info = page
                    .selected_form
                    .as_deref()
                    .and_then(|name| page_forms.iter().find(|f| f.name == name));
                let info_h = 140.0f32;
                let mut total_h = info_h + 14.0;
                total_h += 64.0; // object module block
                total_h += 30.0 + (page_forms.len().max(1) as f32) * 30.0;
                if let Some(info) = selected_info {
                    total_h += 32.0 + 24.0 + 22.0 + 24.0
                        + (info.procedures.len().max(1) as f32) * 18.0
                        + 22.0
                        + (info.element_lines.len().max(1) as f32) * 18.0
                        + if info.attribute_lines.is_empty() {
                            0.0
                        } else {
                            28.0 + info.attribute_lines.len() as f32 * 18.0
                        }
                        + if info.command_lines.is_empty() {
                            0.0
                        } else {
                            28.0 + info.command_lines.len() as f32 * 18.0
                        }
                        + 36.0;
                }
                total_h += 42.0;
                let max_scroll = (total_h - body.height()).max(0.0);
                if wheel != 0.0 {
                    shell.scroll = (shell.scroll - wheel).clamp(0.0, max_scroll);
                } else {
                    shell.scroll = shell.scroll.clamp(0.0, max_scroll);
                }
                let scroll = shell.scroll;
                let cp = p.with_clip_rect(body);
                let mut y = body.top() - scroll;
                // Info card
                let card = egui::Rect::from_min_size(
                    egui::pos2(body.left(), y),
                    egui::vec2(body.width(), info_h),
                );
                cp.rect_filled(card, 0.0, egui::Color32::WHITE);
                cp.rect_stroke(
                    card,
                    0.0,
                    egui::Stroke::new(1.0, egui::Color32::from_rgb(0xD0, 0xD0, 0xD0)),
                    egui::StrokeKind::Inside,
                );
                let lx = card.left() + 14.0;
                let mut ly = card.top() + 10.0;
                text(
                    &cp,
                    lx,
                    ly,
                    &format!("{} «{}»", page.kind.label(), page.name),
                    15.0,
                    HEAD_COLOR,
                );
                ly += 26.0;
                let attr_count = page_cache.attr_count;
                let ts_count = page_cache.ts_count;
                let info_rows: Vec<(&str, String)> = vec![
                    ("Тип объекта", page.kind.label().to_string()),
                    ("Имя", page.name.clone()),
                    ("Синоним", page.title.clone()),
                    ("Раздел", page.section_title.clone()),
                    (
                        "Состав",
                        format!(
                            "реквизитов: {}, табличных частей: {}, форм: {}",
                            attr_count,
                            ts_count,
                            page_forms.len()
                        ),
                    ),
                ];
                for (label, value) in info_rows {
                    text(&cp, lx, ly, label, 12.5, MUTED_TEXT);
                    text(
                        &cp,
                        lx + 112.0,
                        ly,
                        &fit_text(
                            &cp,
                            &value,
                            egui::FontId::proportional(12.5),
                            (card.width() - 126.0).max(80.0),
                        ),
                        12.5,
                        HEAD_COLOR,
                    );
                    ly += 21.0;
                }
                y += info_h + 14.0;
                // Object module summary
                let module_line = if obj_module.trim().is_empty() {
                    "Модуль объекта не задан".to_string()
                } else {
                    let procs = if obj_procedures.is_empty() {
                        "процедур не найдено".to_string()
                    } else {
                        format!("процедуры: {}", obj_procedures.join(", "))
                    };
                    format!(
                        "Модуль объекта: {} строк; {}",
                        obj_module.lines().count(),
                        procs
                    )
                };
                text(&cp, body.left(), y, "Модуль", 14.0, GROUP_COLOR);
                y += 22.0;
                text(
                    &cp,
                    body.left(),
                    y,
                    &fit_text(
                        &cp,
                        &module_line,
                        egui::FontId::proportional(12.5),
                        body.width(),
                    ),
                    12.5,
                    HEAD_COLOR,
                );
                y += 28.0;
                // Forms list with «Открыть форму» buttons
                text(&cp, body.left(), y, "Формы", 14.0, GROUP_COLOR);
                y += 24.0;
                let mut form_buttons: Vec<(egui::Rect, String)> = Vec::new();
                let mut form_rows: Vec<(egui::Rect, Option<String>)> = Vec::new();
                let mut default_form_button: Option<egui::Rect> = None;
                let is_form_open =
                    shell.report_form.as_ref().map(|f| f.object == page.name).unwrap_or(false);
                if page_forms.is_empty() {
                    let default_open = is_form_open
                        && shell
                            .report_form
                            .as_ref()
                            .map(|f| f.default_form)
                            .unwrap_or(false);
                    text(
                        &cp,
                        body.left(),
                        y + 4.0,
                        &fit_text(
                            &cp,
                            "Формы не заданы — доступна форма по умолчанию с реквизитами объекта.",
                            egui::FontId::proportional(12.5),
                            (body.width() - 130.0).max(100.0),
                        ),
                        12.5,
                        MUTED_TEXT,
                    );
                    let btn_rect = egui::Rect::from_min_size(
                        egui::pos2(body.right() - 118.0, y),
                        egui::vec2(118.0, 24.0),
                    );
                    let hovered = pointer.map(|pt| btn_rect.contains(pt)).unwrap_or(false);
                    btn(
                        &cp,
                        btn_rect,
                        if default_open { "Скрыть форму" } else { "Открыть форму" },
                        egui::Color32::WHITE,
                        BTN_BORDER,
                        hovered,
                    );
                    default_form_button = Some(btn_rect);
                    form_rows.push((
                        egui::Rect::from_min_size(
                            egui::pos2(body.left(), y),
                            egui::vec2((body.width() - 126.0).max(100.0), 26.0),
                        ),
                        None,
                    ));
                    y += 32.0;
                } else {
                    for info in page_forms {
                        let desc = format!(
                            "{} «{}» — {}, элементов: {}, команд: {}, {}",
                            if info.kind_label.is_empty() { "Форма" } else { "Форма" },
                            info.name,
                            info.kind_label,
                            info.elements,
                            info.commands,
                            if info.procedures.is_empty() && info.module_source.trim().is_empty() {
                                "без модуля".to_string()
                            } else {
                                format!("процедур: {}", info.procedures.len())
                            }
                        );
                        text(
                            &cp,
                            body.left(),
                            y + 4.0,
                            &fit_text(
                                &cp,
                                &desc,
                                egui::FontId::proportional(12.5),
                                (body.width() - 130.0).max(100.0),
                            ),
                            12.5,
                            HEAD_COLOR,
                        );
                        let is_open = shell
                            .report_form
                            .as_ref()
                            .map(|f| {
                                f.object == page.name
                                    && f.form_name.as_deref() == Some(info.name.as_str())
                            })
                            .unwrap_or(false);
                        let btn_rect = egui::Rect::from_min_size(
                            egui::pos2(body.right() - 118.0, y),
                            egui::vec2(118.0, 24.0),
                        );
                        let hovered = pointer.map(|pt| btn_rect.contains(pt)).unwrap_or(false);
                        btn(
                            &cp,
                            btn_rect,
                            if is_open { "Скрыть форму" } else { "Открыть форму" },
                            egui::Color32::WHITE,
                            BTN_BORDER,
                            hovered,
                        );
                        form_buttons.push((btn_rect, info.name.clone()));
                        form_rows.push((
                            egui::Rect::from_min_size(
                                egui::pos2(body.left(), y),
                                egui::vec2((body.width() - 126.0).max(100.0), 26.0),
                            ),
                            Some(info.name.clone()),
                        ));
                        y += 30.0;
                    }
                }
                // Selected form preview
                let mut toggle_form: Option<egui::Rect> = None;
                let mut run_form: Option<egui::Rect> = None;
                let mut run_form_proc: Option<String> = None;
                if let Some(info) = selected_info {
                    y += 4.0;
                    text(
                        &cp,
                        body.left(),
                        y,
                        &format!("Форма «{}» — {}", info.name, info.kind_label),
                        14.0,
                        GROUP_COLOR,
                    );
                    y += 24.0;
                    text(
                        &cp,
                        body.left(),
                        y,
                        &format!(
                            "Элементов: {}, команд в макете: {}, процедур модуля: {}",
                            info.elements,
                            info.commands,
                            info.procedures.len()
                        ),
                        12.5,
                        MUTED_TEXT,
                    );
                    y += 22.0;
                    let cmds = if info.command_names.is_empty() {
                        "Команды: не заданы".to_string()
                    } else {
                        format!("Команды: {}", info.command_names.join(", "))
                    };
                    text(
                        &cp,
                        body.left(),
                        y,
                        &fit_text(
                            &cp,
                            &cmds,
                            egui::FontId::proportional(12.5),
                            body.width(),
                        ),
                        12.5,
                        HEAD_COLOR,
                    );
                    y += 24.0;
                    let procs = if info.procedures.is_empty() {
                        "Процедуры модуля: не найдены".to_string()
                    } else {
                        format!("Процедуры модуля: {}", info.procedures.join(", "))
                    };
                    text(
                        &cp,
                        body.left(),
                        y,
                        &fit_text(
                            &cp,
                            &procs,
                            egui::FontId::proportional(12.5),
                            body.width(),
                        ),
                        12.5,
                        HEAD_COLOR,
                    );
                    y += 24.0;
                    if let Some(proc_name) = ent_first_no_arg_procedure(&info.module_source) {
                        let r = egui::Rect::from_min_size(
                            egui::pos2(body.left(), y),
                            egui::vec2(180.0, 24.0),
                        );
                        let hovered = pointer.map(|pt| r.contains(pt)).unwrap_or(false);
                        btn(
                            &cp,
                            r,
                            &format!("Выполнить {}", proc_name),
                            egui::Color32::WHITE,
                            BTN_BORDER,
                            hovered,
                        );
                        run_form = Some(r);
                        run_form_proc = Some(proc_name);
                    } else if info.module_source.trim().is_empty() {
                        text(
                            &cp,
                            body.left(),
                            y + 4.0,
                            "Модуль формы пуст — запускать нечего.",
                            12.5,
                            MUTED_TEXT,
                        );
                    } else {
                        text(
                            &cp,
                            body.left(),
                            y + 4.0,
                            "Нет процедуры без параметров для запуска.",
                            12.5,
                            MUTED_TEXT,
                        );
                    }
                    let close_r = egui::Rect::from_min_size(
                        egui::pos2(body.left() + 190.0, y),
                        egui::vec2(130.0, 24.0),
                    );
                    let hovered = pointer.map(|pt| close_r.contains(pt)).unwrap_or(false);
                    btn(
                        &cp,
                        close_r,
                        "Закрыть форму",
                        egui::Color32::WHITE,
                        BTN_BORDER,
                        hovered,
                    );
                    toggle_form = Some(close_r);
                    y += 30.0;
                    if !info.attribute_lines.is_empty() {
                        text(
                            &cp,
                            body.left(),
                            y,
                            &format!(
                                "Реквизиты формы ({}):",
                                info.attribute_lines.len()
                            ),
                            12.5,
                            MUTED_TEXT,
                        );
                        y += 20.0;
                        for line in &info.attribute_lines {
                            text(
                                &cp,
                                body.left() + 4.0,
                                y,
                                &fit_text(
                                    &cp,
                                    line,
                                    egui::FontId::proportional(12.0),
                                    (body.width() - 8.0).max(80.0),
                                ),
                                12.0,
                                HEAD_COLOR,
                            );
                            y += 18.0;
                        }
                        y += 6.0;
                    }
                    if !info.command_lines.is_empty() {
                        text(
                            &cp,
                            body.left(),
                            y,
                            &format!("Команды формы ({}):", info.command_lines.len()),
                            12.5,
                            MUTED_TEXT,
                        );
                        y += 20.0;
                        for line in &info.command_lines {
                            text(
                                &cp,
                                body.left() + 4.0,
                                y,
                                &fit_text(
                                    &cp,
                                    line,
                                    egui::FontId::proportional(12.0),
                                    (body.width() - 8.0).max(80.0),
                                ),
                                12.0,
                                HEAD_COLOR,
                            );
                            y += 18.0;
                        }
                        y += 6.0;
                    }
                    text(
                        &cp,
                        body.left(),
                        y,
                        &format!(
                            "Элементы макета формы ({}):",
                            info.element_lines.len()
                        ),
                        12.5,
                        MUTED_TEXT,
                    );
                    y += 20.0;
                    if info.element_lines.is_empty() {
                        text(
                            &cp,
                            body.left(),
                            y,
                            "Макет формы не содержит элементов.",
                            12.5,
                            MUTED_TEXT,
                        );
                        y += 18.0;
                    } else {
                        for line in &info.element_lines {
                            text(
                                &cp,
                                body.left() + 4.0,
                                y,
                                &fit_text(
                                    &cp,
                                    line,
                                    egui::FontId::proportional(12.0),
                                    (body.width() - 8.0).max(80.0),
                                ),
                                12.0,
                                HEAD_COLOR,
                            );
                            y += 18.0;
                        }
                    }
                    y += 6.0;
                }
                // «Выполнить» for the object module (report / data processor)
                let mut run_object: Option<egui::Rect> = None;
                let mut run_object_proc: Option<String> = None;
                if matches!(page.kind, EntItemKind::Report | EntItemKind::DataProcessor) {
                    if let Some(proc_name) = ent_first_no_arg_procedure(obj_module) {
                        let r = egui::Rect::from_min_size(
                            egui::pos2(body.left(), y),
                            egui::vec2(210.0, 26.0),
                        );
                        let hovered = pointer.map(|pt| r.contains(pt)).unwrap_or(false);
                        btn(
                            &cp,
                            r,
                            &format!("Выполнить {}", proc_name),
                            egui::Color32::WHITE,
                            BTN_BORDER,
                            hovered,
                        );
                        run_object = Some(r);
                        run_object_proc = Some(proc_name);
                    } else {
                        text(
                            &cp,
                            body.left(),
                            y + 4.0,
                            if obj_module.trim().is_empty() {
                                "Запуск недоступен: модуль объекта не задан."
                            } else {
                                "Запуск недоступен: в модуле нет процедуры без параметров."
                            },
                            12.5,
                            MUTED_TEXT,
                        );
                    }
                }
                if max_scroll > 0.0 {
                    let sb = egui::Rect::from_min_size(
                        egui::pos2(content_rect.right() - 10.0, body.top()),
                        egui::vec2(6.0, body.height()),
                    );
                    p.rect_filled(sb, 0.0, egui::Color32::from_rgb(0xE8, 0xE8, 0xE8));
                    let thumb_h = (body.height() * body.height() / total_h).clamp(24.0, body.height());
                    let thumb_y = body.top() + (scroll / max_scroll) * (body.height() - thumb_h);
                    p.rect_filled(
                        egui::Rect::from_min_size(egui::pos2(sb.left(), thumb_y), egui::vec2(6.0, thumb_h)),
                        0.0,
                        egui::Color32::from_rgb(0xB0, 0xB0, 0xB0),
                    );
                }
                if content_clicked && shell.report_form.is_none() {
                    if let Some(pos) = pointer {
                        let mut clicked_run: Option<(&str, String)> = None;
                        if let Some(r) = run_object {
                            if r.contains(pos) {
                                if let Some(proc) = run_object_proc.clone() {
                                    clicked_run = Some((obj_module, proc));
                                }
                            }
                        }
                        if clicked_run.is_none() {
                            if let Some(r) = run_form {
                                if r.contains(pos) {
                                    if let Some(info) = selected_info {
                                        if let Some(proc) = run_form_proc.clone() {
                                            clicked_run = Some((info.module_source.as_str(), proc));
                                        }
                                    }
                                }
                            }
                        }
                        if let Some((source, proc_name)) = clicked_run {
                            match ent_run_page_procedure(
                                &mut self.session.db,
                                source,
                                &proc_name,
                            ) {
                                Ok(detail) => {
                                    self.persist_data_snapshot();
                                    self.toast_lines = Some((
                                        "Обработчик выполнен".to_string(),
                                        detail,
                                        now,
                                    ));
                                }
                                Err(e) => {
                                    self.toast_lines = Some((
                                        "Ошибка выполнения".to_string(),
                                        e,
                                        now,
                                    ));
                                }
                            }
                        } else if let Some(r) = toggle_form {
                            if r.contains(pos) {
                                if let Some(pg) = shell.page.as_mut() {
                                    pg.selected_form = None;
                                }
                                shell.report_form = None;
                                shell.scroll = 0.0;
                            }
                        } else if let Some(r) = default_form_button {
                            if r.contains(pos) {
                                let default_open = shell
                                    .report_form
                                    .as_ref()
                                    .map(|f| f.object == page.name && f.default_form)
                                    .unwrap_or(false);
                                if default_open {
                                    shell.report_form = None;
                                    if let Some(pg) = shell.page.as_mut() {
                                        pg.selected_form = None;
                                    }
                                } else {
                                    match open_ent_report_form(
                                        &mut self.session.db,
                                        &page,
                                        None,
                                    ) {
                                        Ok(form) => {
                                            shell.report_form = Some(form);
                                            if let Some(pg) = shell.page.as_mut() {
                                                pg.selected_form = None;
                                            }
                                        }
                                        Err(e) => {
                                            self.toast_lines = Some((
                                                "Ошибка открытия формы".to_string(),
                                                e,
                                                now,
                                            ));
                                        }
                                    }
                                }
                                shell.scroll = 0.0;
                            }
                        } else {
                            let mut handled = false;
                            for (rect, name) in &form_buttons {
                                if rect.contains(pos) {
                                    let is_open = shell
                                        .report_form
                                        .as_ref()
                                        .map(|f| {
                                            f.object == page.name
                                                && f.form_name.as_deref()
                                                    == Some(name.as_str())
                                        })
                                        .unwrap_or(false);
                                    if is_open {
                                        shell.report_form = None;
                                        if let Some(pg) = shell.page.as_mut() {
                                            pg.selected_form = None;
                                        }
                                    } else {
                                        match open_ent_report_form(
                                            &mut self.session.db,
                                            &page,
                                            Some(name),
                                        ) {
                                            Ok(form) => {
                                                shell.report_form = Some(form);
                                                if let Some(pg) = shell.page.as_mut() {
                                                    pg.selected_form = Some(name.clone());
                                                }
                                            }
                                            Err(e) => {
                                                self.toast_lines = Some((
                                                    "Ошибка открытия формы".to_string(),
                                                    e,
                                                    now,
                                                ));
                                            }
                                        }
                                    }
                                    shell.scroll = 0.0;
                                    handled = true;
                                    break;
                                }
                            }
                            if !handled && dbl_clicked {
                                for (rect, name) in &form_rows {
                                    if rect.contains(pos) {
                                        match open_ent_report_form(
                                            &mut self.session.db,
                                            &page,
                                            name.as_deref(),
                                        ) {
                                            Ok(form) => {
                                                if let Some(pg) = shell.page.as_mut() {
                                                    pg.selected_form = name.clone();
                                                }
                                                shell.report_form = Some(form);
                                            }
                                            Err(e) => {
                                                self.toast_lines = Some((
                                                    "Ошибка открытия формы".to_string(),
                                                    e,
                                                    now,
                                                ));
                                            }
                                        }
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            } else if let Some(section) = shell.sections.get(shell.active) {
                let sec_title = section.title.clone();
                let blocks = section_blocks(section);
                text(
                    p,
                    content_rect.left() + SIDE_PAD,
                    content_rect.top() + 20.0,
                    &fit_text(
                        p,
                        &sec_title,
                        egui::FontId::proportional(22.0),
                        (content_rect.width() - 2.0 * SIDE_PAD).max(120.0),
                    ),
                    22.0,
                    HEAD_COLOR,
                );
                if let Some(user) = shell.user.as_ref() {
                    p.text(
                        egui::pos2(content_rect.right() - SIDE_PAD, content_rect.top() + 30.0),
                        egui::Align2::RIGHT_TOP,
                        format!("Пользователь: {}", user),
                        egui::FontId::proportional(12.5),
                        MUTED_TEXT,
                    );
                }
                p.line_segment(
                    [
                        egui::pos2(content_rect.left() + SIDE_PAD, content_rect.top() + 56.0),
                        egui::pos2(content_rect.right() - SIDE_PAD, content_rect.top() + 56.0),
                    ],
                    egui::Stroke::new(1.0, SEPARATOR),
                );
                let body = egui::Rect::from_min_max(
                    egui::pos2(content_rect.left(), content_rect.top() + 66.0),
                    egui::pos2(content_rect.right(), bottom),
                );
                let lay_w = (body.width() - 2.0 * SIDE_PAD).max(120.0);
                let lay_h = (body.height() - 8.0).max(80.0);
                let layout = layout_ent_blocks(&blocks, body.left() + SIDE_PAD, lay_w, lay_h);
                let max_scroll = (layout.content_h - lay_h).max(0.0);
                if wheel != 0.0 {
                    shell.scroll = (shell.scroll - wheel).clamp(0.0, max_scroll);
                } else {
                    shell.scroll = shell.scroll.clamp(0.0, max_scroll);
                }
                let hits = paint_ent_page(
                    p,
                    ctx,
                    body,
                    &blocks,
                    &layout,
                    shell.scroll,
                    pointer,
                    !modal_login && !shell.search_open && shell.top_panel == EntTopPanel::None,
                );
                if content_clicked {
                    if let Some(pos) = pointer {
                        if let Some((_, item)) = hits.iter().find(|(r, _)| r.contains(pos)) {
                            pending_item = Some(item.clone());
                        }
                    }
                }
            }
        }

        // ---- open report/data-processor form window ------------------------
        if has_screen {
            // Another screen (catalog/document list or item) is in front.
            shell.report_form = None;
        } else if let Some(page) = shell.page.clone() {
            if shell
                .report_form
                .as_ref()
                .map(|f| f.object != page.name)
                .unwrap_or(false)
            {
                shell.report_form = None;
            }
            if let Some(form) = shell.report_form.as_mut() {
                let dir = self.report_export_dir();
                let outcome =
                    draw_report_form_window(ctx, &page, form, &mut self.session.db);
                if let Some((title, table)) = outcome.preview {
                    report_ui::open_with_dir(title, table, dir.clone());
                }
                if let Some(format) = outcome.export {
                    let title = format!("{} — {}", page.title, form.window_title());
                    match write_report_form_export(&dir, &title, format, form) {
                        Ok(path) => form
                            .messages
                            .push(format!("Сохранено: {}", path.display())),
                        Err(error) => form
                            .messages
                            .push(format!("Не удалось сохранить файл: {}", error)),
                    }
                }
                if outcome.persist {
                    self.persist_data_snapshot();
                }
                if outcome.close {
                    shell.report_form = None;
                    if let Some(pg) = shell.page.as_mut() {
                        pg.selected_form = None;
                    }
                }
            }
        } else {
            shell.report_form = None;
        }

        // ---- favorite star for the current page / open list -----------------
        if !modal_login && !shell.search_open && shell.active < shell.sections.len() {
            let cfg = &self.session.db.config;
            let star_place: Option<(egui::Rect, EntPlace)> = if has_screen {
                let list_obj = self.current_list_object().or_else(|| {
                    self.register_list
                        .as_ref()
                        .map(|r| (r.list.object.clone(), r.list.object_kind.clone()))
                });
                list_obj.and_then(|(name, kind)| {
                    let ik = match kind {
                        ObjectKind::Catalog => EntItemKind::Catalog,
                        ObjectKind::Document => EntItemKind::Document,
                        ObjectKind::AccumulationRegister
                        | ObjectKind::InformationRegister => EntItemKind::Register,
                        _ => return None,
                    };
                    let title = ent_object_display_title(cfg, &name);
                    let (sid, stitle) = shell
                        .sections
                        .get(shell.active)
                        .filter(|s| !s.home)
                        .map(|s| (Some(s.id.clone()), Some(s.title.clone())))
                        .unwrap_or((None, None));
                    Some((
                        egui::Rect::from_min_size(
                            egui::pos2(content_rect.left() + 78.0, content_rect.top() + 8.0),
                            egui::vec2(28.0, 26.0),
                        ),
                        EntPlace::Item {
                            item: EntItem {
                                name,
                                title,
                                kind: ik,
                            },
                            section_id: sid,
                            section_title: stitle,
                        },
                    ))
                })
            } else if shell.active == 0 {
                None
            } else if let Some(page) = shell.page.as_ref() {
                let w_title = p
                    .layout_no_wrap(
                        page.title.clone(),
                        egui::FontId::proportional(22.0),
                        egui::Color32::BLACK,
                    )
                    .size()
                    .x;
                let sec = &shell.sections[shell.active];
                Some((
                    egui::Rect::from_min_size(
                        egui::pos2(
                            content_rect.left() + SIDE_PAD + w_title + 10.0,
                            content_rect.top() + 18.0,
                        ),
                        egui::vec2(26.0, 26.0),
                    ),
                    EntPlace::Item {
                        item: EntItem {
                            name: page.name.clone(),
                            title: page.title.clone(),
                            kind: page.kind,
                        },
                        section_id: Some(sec.id.clone()),
                        section_title: Some(sec.title.clone()),
                    },
                ))
            } else {
                let sec = &shell.sections[shell.active];
                let w_title = p
                    .layout_no_wrap(
                        sec.title.clone(),
                        egui::FontId::proportional(22.0),
                        egui::Color32::BLACK,
                    )
                    .size()
                    .x;
                Some((
                    egui::Rect::from_min_size(
                        egui::pos2(
                            content_rect.left() + SIDE_PAD + w_title + 10.0,
                            content_rect.top() + 18.0,
                        ),
                        egui::vec2(26.0, 26.0),
                    ),
                    EntPlace::Section {
                        id: sec.id.clone(),
                        title: sec.title.clone(),
                    },
                ))
            };
            if let Some((sr, place)) = star_place {
                let fav = shell.favorites.contains(&place);
                let hovered = shell.top_panel == EntTopPanel::None
                    && pointer.map(|pt| sr.contains(pt)).unwrap_or(false);
                if has_screen && fav {
                    // Cover the hollow star drawn by the form header before
                    // painting the filled favorite star on top.
                    p.rect_filled(sr, 0.0, egui::Color32::WHITE);
                }
                if hovered {
                    p.rect_filled(
                        sr,
                        egui::CornerRadius::same(3),
                        egui::Color32::from_rgba_unmultiplied(0, 0, 0, 16),
                    );
                    ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if has_screen {
                    if fav {
                        p.text(
                            sr.center(),
                            egui::Align2::CENTER_CENTER,
                            "★",
                            egui::FontId::proportional(16.0),
                            egui::Color32::from_rgb(0xD9, 0x9A, 0x00),
                        );
                    }
                } else {
                    p.text(
                        sr.center(),
                        egui::Align2::CENTER_CENTER,
                        if fav { "★" } else { "☆" },
                        egui::FontId::proportional(18.0),
                        if fav {
                            egui::Color32::from_rgb(0xD9, 0x9A, 0x00)
                        } else if hovered {
                            egui::Color32::from_rgb(0x50, 0x50, 0x50)
                        } else {
                            egui::Color32::from_rgb(0x8A, 0x86, 0x6E)
                        },
                    );
                }
                if clicked && hovered {
                    pending_places = Some(EntPlaceAction::ToggleFavorite(place));
                }
            }
        }

        // ---- title-bar popovers (Избранное / История / Меню / О программе) --
        if shell.top_panel != EntTopPanel::None && !modal_login && !shell.search_open {
            let kind = shell.top_panel;
            let rows_count = match kind {
                EntTopPanel::Favorites => shell.favorites.len().min(10),
                EntTopPanel::History => shell.history.len().min(10),
                EntTopPanel::Menu => 6,
                _ => 0,
            };
            let popup = ent_top_panel_rect(rect, kind, rows_count);
            let row_rects = ent_top_panel_row_rects(popup, kind, rows_count);
            let footer = ent_top_panel_footer_rect(popup);
            draw_ent_top_panel(
                p,
                ctx,
                popup,
                kind,
                &shell.favorites,
                &shell.history,
                &row_rects,
                footer,
                pointer,
            );
            if clicked {
                if let Some(pos) = pointer {
                    let on_icon = ent_title_icon_rects(x, y, w)
                        .iter()
                        .any(|r| r.contains(pos));
                    if popup.contains(pos) {
                        match kind {
                            EntTopPanel::Favorites => {
                                if let Some(i) = row_rects.iter().position(|r| r.contains(pos)) {
                                    if ent_top_panel_remove_rect(row_rects[i]).contains(pos) {
                                        if i < shell.favorites.len() {
                                            pending_places =
                                                Some(EntPlaceAction::RemoveFavorite(i));
                                        }
                                    } else if let Some(place) = shell.favorites.get(i).cloned() {
                                        pending_place = Some(place);
                                    }
                                } else if footer.contains(pos) {
                                    pending_places = Some(EntPlaceAction::ClearFavorites);
                                }
                            }
                            EntTopPanel::History => {
                                if let Some(i) = row_rects.iter().position(|r| r.contains(pos)) {
                                    if let Some(place) = shell.history.get(i).cloned() {
                                        pending_place = Some(place);
                                    }
                                } else if footer.contains(pos) {
                                    pending_places = Some(EntPlaceAction::ClearHistory);
                                }
                            }
                            EntTopPanel::Menu => {
                                if let Some(i) = row_rects.iter().position(|r| r.contains(pos)) {
                                    match i {
                                        0 => {
                                            shell.top_panel = EntTopPanel::None;
                                            shell.search_open = true;
                                            shell.search_query.clear();
                                            shell.search_sel = 0;
                                            shell.search_focus = true;
                                        }
                                        1 => shell.top_panel = EntTopPanel::Favorites,
                                        2 => shell.top_panel = EntTopPanel::History,
                                        3 => shell.top_panel = EntTopPanel::About,
                                        4 => {
                                            shell.top_panel = EntTopPanel::None;
                                            pending_switch_user = true;
                                        }
                                        5 => {
                                            shell.top_panel = EntTopPanel::None;
                                            super::settings_window::open();
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            _ => {}
                        }
                    } else if !on_icon && !title_search.contains(pos) {
                        shell.top_panel = EntTopPanel::None;
                    }
                }
            }
        }

        // ---- title-bar search: active box, results dropdown, text field ----
        if shell.search_open && !modal_login {
            p.rect_filled(title_search, 0.0, egui::Color32::WHITE);
            p.rect_stroke(
                title_search,
                0.0,
                egui::Stroke::new(1.0, egui::Color32::from_rgb(0x4A, 0x86, 0xC8)),
                egui::StrokeKind::Inside,
            );
            text(
                p,
                title_search.left() + 6.0,
                title_search.top() + 4.0,
                "⌕",
                12.0,
                egui::Color32::BLACK,
            );
            let clear_rect = ent_search_clear_rect(title_search);
            if !shell.search_query.is_empty() {
                let clear_hover = pointer.map(|pt| clear_rect.contains(pt)).unwrap_or(false);
                p.text(
                    clear_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "✕",
                    egui::FontId::proportional(10.0),
                    if clear_hover {
                        egui::Color32::from_rgb(0x40, 0x40, 0x40)
                    } else {
                        egui::Color32::from_rgb(0xA0, 0xA0, 0xA0)
                    },
                );
            }
            let popup = ent_search_popup_rect(rect, title_search, search_results.len());
            let row_rects = draw_ent_search_popup(
                p,
                ctx,
                popup,
                &search_results,
                shell.search_sel,
                shell.search_query.trim().is_empty(),
                pointer,
            );
            if clicked {
                if let Some(pos) = pointer {
                    if let Some((idx, _)) =
                        row_rects.iter().enumerate().find(|(_, r)| r.contains(pos))
                    {
                        let hit = search_results[idx].hit.clone();
                        shell.search_open = false;
                        shell.search_query.clear();
                        shell.search_sel = 0;
                        shell.search_focus = false;
                        pending_search = Some(hit);
                    } else if !popup.contains(pos) && !title_search.contains(pos) {
                        shell.search_open = false;
                        shell.search_query.clear();
                        shell.search_sel = 0;
                        shell.search_focus = false;
                    }
                }
            }
            if shell.search_open {
                let mut query = shell.search_query.clone();
                let want_focus = shell.search_focus;
                let edit_w = (title_search.width()
                    - 22.0
                    - if query.is_empty() { 6.0 } else { 24.0 })
                    .max(40.0);
                egui::Area::new(egui::Id::unique("remove1c_ent_search_box"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(egui::pos2(
                        title_search.left() + 21.0,
                        title_search.top() + 2.5,
                    ))
                    .show(ctx, |ui| {
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut query)
                                .id(egui::Id::unique("remove1c_ent_search_input"))
                                .frame(egui::Frame::NONE)
                                .margin(egui::Margin::symmetric(0, 0))
                                .desired_width(edit_w)
                                .font(egui::FontId::proportional(13.0))
                                .text_color(egui::Color32::BLACK)
                                .hint_text("Поиск"),
                        );
                        if want_focus {
                            resp.request_focus();
                        }
                    });
                shell.search_focus = false;
                if query != shell.search_query {
                    shell.search_query = query;
                    shell.search_sel = 0;
                }
            }
        }

        // ---- modal «Выбор пользователя» dialog ------------------------------
        if modal_login {
            let (row, confirmed) = ent_login_click(
                rect,
                shell.users.len(),
                shell.login_sel,
                pointer,
                clicked,
                dbl_clicked,
            );
            draw_ent_login_dialog(
                p,
                ctx,
                rect,
                &shell.users,
                shell.login_sel,
                shell.login_error.as_deref(),
                pointer,
            );
            if let Some(idx) = row {
                shell.login_sel = idx;
                shell.login_error = None;
            }
            if confirmed {
                if shell.users.is_empty() {
                    shell.user = None;
                    shell.login_error =
                        Some("Нет доступных пользователей для входа".to_string());
                } else {
                    let idx = shell.login_sel.min(shell.users.len() - 1);
                    let user = shell.users[idx].clone();
                    match self.session.login(&user) {
                        Ok(()) => {
                            let canonical = self
                                .session
                                .current_user()
                                .unwrap_or(&user)
                                .to_string();
                            shell.user = Some(canonical.clone());
                            shell.login_error = None;
                            confirmed_user = Some(canonical);
                        }
                        Err(_) => {
                            shell.user = None;
                            shell.login_error = Some(ent_login_error_message(
                                &self.session.db,
                                &user,
                            ));
                        }
                    }
                }
            }
        }

        self.enterprise_shell = Some(shell);
        self.enterprise_shell_drawing = false;
        if let Some(user) = confirmed_user {
            self.ent_login_user(&user);
        }
        if pending_switch_user {
            self.ent_switch_user();
            return;
        }
        if let Some(action) = pending_places {
            match action {
                EntPlaceAction::ToggleFavorite(place) => {
                    self.ent_toggle_favorite(place);
                }
                EntPlaceAction::RemoveFavorite(idx) => self.ent_remove_favorite(idx),
                EntPlaceAction::ClearFavorites => self.ent_clear_favorites(),
                EntPlaceAction::ClearHistory => self.ent_clear_history(),
            }
        }
        if let Some(idx) = panel_click {
            self.ent_activate_section(idx);
        } else if pending_back {
            if let Some(shell) = self.enterprise_shell.as_mut() {
                shell.page = None;
                shell.scroll = 0.0;
            }
        } else if let Some(hit) = pending_search {
            self.ent_apply_search_hit(hit);
        } else if let Some(place) = pending_place {
            self.ent_apply_place(&place);
        } else if let Some(item) = pending_item {
            self.ent_open_item(&item);
        }
    }
}

/// Export format button of the report/data-processor form result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReportExportFormat {
    Csv,
    Html,
    SpreadsheetXml,
}

/// Writes the current result of a report/DCS form to `dir` as CSV, HTML or
/// SpreadsheetML 2003 XML and returns the written path. Uses the styled DCS
/// variants when the last result came from a DCS variant (appearance colors,
/// background, bold/italic, alignment, replacement/formatted texts, hidden
/// rows/columns/cells) and the plain table otherwise.
pub(super) fn write_report_form_export(
    dir: &std::path::Path,
    title: &str,
    format: ReportExportFormat,
    form: &remove_1c::forms::ObjectForm,
) -> std::io::Result<std::path::PathBuf> {
    let (extension, content) = match format {
        ReportExportFormat::Csv => (
            "csv",
            form.result_export_csv().ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::NotFound, "нет результата отчёта")
            })?,
        ),
        ReportExportFormat::Html => {
            let html = form.result_export_html(title).ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::NotFound, "нет результата отчёта")
            })?;
            let with_print = html.replacen(
                "</style>",
                &format!("{}</style>", report_ui::PRINT_LAYOUT_CSS),
                1,
            );
            ("html", with_print)
        }
        ReportExportFormat::SpreadsheetXml => (
            "xml",
            form.result_export_spreadsheet_xml(title).ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::NotFound, "нет результата отчёта")
            })?,
        ),
    };
    std::fs::create_dir_all(dir)?;
    let stem = report_ui::sanitize_file_stem(title);
    let mut path = dir.join(format!("{}.{}", stem, extension));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{}_{}.{}", stem, n, extension));
        n += 1;
    }
    std::fs::write(&path, content)?;
    Ok(path)
}

/// Deferred side effects of one report/data-processor form frame.
#[derive(Default)]
struct ReportFormWindowOutcome {
    close: bool,
    persist: bool,
    preview: Option<(String, remove_1c::report::ReportTable)>,
    export: Option<ReportExportFormat>,
}

/// Parsed GUI metadata of one DCS template (variants and parameters).
struct DcsFormMeta {
    name: String,
    variants: Vec<String>,
    parameters: Vec<remove_1c::query::dcs::ParameterDef>,
}

fn dcs_form_meta(
    form: &remove_1c::forms::ObjectForm,
    db: &Db,
) -> Vec<DcsFormMeta> {
    form.data_composition_templates(db)
        .into_iter()
        .map(|name| match form.data_composition_report(db, Some(&name)) {
            Ok(report) => {
                let variants = if report.variant_names().is_empty() {
                    (1..=report.variant_count())
                        .map(|index| format!("Вариант {}", index))
                        .collect()
                } else {
                    report.variant_names().to_vec()
                };
                DcsFormMeta {
                    name,
                    variants,
                    parameters: report.schema.parameters.clone(),
                }
            }
            Err(_) => DcsFormMeta {
                name,
                variants: Vec::new(),
                parameters: Vec::new(),
            },
        })
        .collect()
}

fn dcs_form_params(
    form: &remove_1c::forms::ObjectForm,
    meta: &DcsFormMeta,
) -> std::collections::BTreeMap<String, Value> {
    let mut params = std::collections::BTreeMap::new();
    for parameter in &meta.parameters {
        let key = format!("{}::{}", meta.name, parameter.name);
        let Some(input) = form.dcs_parameter_inputs.get(&key) else {
            continue;
        };
        let trimmed = input.trim();
        if trimmed.is_empty() {
            continue;
        }
        let default_text = remove_1c::query::dcs::dcs_parameter_default_text(parameter);
        if trimmed == default_text.trim() {
            continue;
        }
        params.insert(
            parameter.name.clone(),
            remove_1c::query::dcs::coerce_dcs_parameter_value(parameter, input),
        );
    }
    params
}

/// Number of columns of a [`ReportTable`](remove_1c::report::ReportTable):
/// named columns when present, otherwise the widest row.
fn report_table_cols(table: &remove_1c::report::ReportTable) -> usize {
    if !table.columns.is_empty() {
        table.columns.len()
    } else {
        table.rows.iter().map(|r| r.len()).max().unwrap_or(0)
    }
}

/// Renders a limited grid of a report table inside the form window.
fn render_report_table(
    ui: &mut egui::Ui,
    table: &remove_1c::report::ReportTable,
    id: &str,
    max_rows: usize,
) {
    if table.rows.is_empty() && table.columns.is_empty() {
        ui.label(egui::RichText::new("Таблица пуста").weak());
        return;
    }
    let cols = report_table_cols(table);
    egui::Grid::new(format!("ent_report_form_tbl_{}", id))
        .striped(true)
        .min_col_width(40.0)
        .show(ui, |ui| {
            if !table.columns.is_empty() {
                for col in &table.columns {
                    ui.strong(col);
                }
                ui.end_row();
            }
            for row in table.rows.iter().take(max_rows) {
                let n = cols.max(row.len());
                for i in 0..n {
                    ui.label(row.get(i).map(String::as_str).unwrap_or(""));
                }
                ui.end_row();
            }
        });
    if table.rows.len() > max_rows {
        ui.label(
            egui::RichText::new(format!(
                "… ещё {} строк",
                table.rows.len() - max_rows
            ))
            .weak(),
        );
    }
}

/// Parses a DCS color (`#RGB`, `#RRGGBB`, `#RRGGBBAA` or common CSS names)
/// into an egui color for the styled preview. Unsupported values are ignored.
fn styled_cell_color(text: &str) -> Option<egui::Color32> {
    let trimmed = text.trim();
    if let Some(hex) = trimmed.strip_prefix('#') {
        if !hex.is_ascii() {
            return None;
        }
        let parse_pair = |pair: &str| u8::from_str_radix(pair, 16).ok();
        return match hex.len() {
            3 => {
                let mut digits = hex.chars().map(|c| c.to_digit(16));
                let r = digits.next()?? as u8;
                let g = digits.next()?? as u8;
                let b = digits.next()?? as u8;
                Some(egui::Color32::from_rgb(r * 17, g * 17, b * 17))
            }
            6 | 8 => {
                let r = parse_pair(hex.get(0..2)?)?;
                let g = parse_pair(hex.get(2..4)?)?;
                let b = parse_pair(hex.get(4..6)?)?;
                let a = if hex.len() == 8 {
                    parse_pair(hex.get(6..8)?)?
                } else {
                    0xFF
                };
                Some(egui::Color32::from_rgba_unmultiplied(r, g, b, a))
            }
            _ => None,
        };
    }
    match trimmed.to_lowercase().as_str() {
        "black" | "чёрный" | "черный" => Some(egui::Color32::from_rgb(0, 0, 0)),
        "white" | "белый" => Some(egui::Color32::from_rgb(0xFF, 0xFF, 0xFF)),
        "red" | "красный" => Some(egui::Color32::from_rgb(0xC0, 0x20, 0x20)),
        "green" | "зелёный" | "зеленый" => Some(egui::Color32::from_rgb(0x20, 0x80, 0x20)),
        "blue" | "синий" => Some(egui::Color32::from_rgb(0x20, 0x40, 0xC0)),
        "yellow" | "жёлтый" | "желтый" => Some(egui::Color32::from_rgb(0xFF, 0xF0, 0x60)),
        "gray" | "grey" | "серый" => Some(egui::Color32::from_rgb(0x80, 0x80, 0x80)),
        _ => None,
    }
}

/// Renders a styled DCS result in the form window: hidden rows/columns are
/// omitted, hidden cells blanked, cell text colors/background, bold/italic
/// and horizontal alignment are applied.
fn render_styled_report_table(
    ui: &mut egui::Ui,
    styled: &remove_1c::report::StyledReportTable,
    id: &str,
    max_rows: usize,
) {
    let visible_columns = styled.appearance.visible_columns();
    let visible_rows = styled.appearance.visible_rows();
    if visible_rows.is_empty() && visible_columns.is_empty() {
        ui.label(egui::RichText::new("Таблица пуста").weak());
        return;
    }
    egui::Grid::new(format!("ent_report_form_styled_tbl_{}", id))
        .striped(true)
        .min_col_width(40.0)
        .show(ui, |ui| {
            if !visible_columns.is_empty() {
                for &column in &visible_columns {
                    let title = styled
                        .table
                        .columns
                        .get(column)
                        .cloned()
                        .unwrap_or_default();
                    ui.strong(title);
                }
                ui.end_row();
            }
            for &row_index in visible_rows.iter().take(max_rows) {
                for &column in &visible_columns {
                    let cell = styled.appearance.cell(row_index, column);
                    let appearance = cell.cloned().unwrap_or_default();
                    let hidden = appearance.hidden == Some(true);
                    let text = if hidden {
                        String::new()
                    } else {
                        styled
                            .table
                            .rows
                            .get(row_index)
                            .and_then(|row| row.get(column))
                            .cloned()
                            .unwrap_or_default()
                    };
                    let mut rich = egui::RichText::new(text);
                    if let Some(color) = appearance
                        .color
                        .as_deref()
                        .and_then(styled_cell_color)
                    {
                        rich = rich.color(color);
                    }
                    if appearance.bold == Some(true) {
                        rich = rich.strong();
                    }
                    if appearance.italic == Some(true) {
                        rich = rich.italics();
                    }
                    let mut frame = egui::Frame::NONE;
                    if let Some(background) = appearance
                        .background
                        .as_deref()
                        .and_then(styled_cell_color)
                    {
                        frame = frame
                            .fill(background)
                            .inner_margin(egui::Margin::symmetric(2, 1));
                    }
                    let horizontal = match appearance
                        .horizontal_align
                        .as_deref()
                        .map(|align| align.trim().to_lowercase())
                        .as_deref()
                    {
                        Some("center") | Some("центр") => egui::Align::Center,
                        Some("right") | Some("право") => egui::Align::Max,
                        _ => egui::Align::Min,
                    };
                    frame.show(ui, |ui| {
                        ui.with_layout(egui::Layout::top_down(horizontal), |ui| {
                            ui.add(egui::Label::new(rich));
                        });
                    });
                }
                ui.end_row();
            }
        });
    if visible_rows.len() > max_rows {
        ui.label(
            egui::RichText::new(format!(
                "… ещё {} строк",
                visible_rows.len() - max_rows
            ))
            .weak(),
        );
    }
}

/// Displayed value of an element bound to a form data path
/// (`Реквизит`, `Таблица.Колонка`, `Объект.Атрибут`).
fn report_form_element_value(
    form: &remove_1c::forms::ObjectForm,
    data_path: &str,
) -> String {
    let path = data_path.trim();
    if path.is_empty() {
        return "—".to_string();
    }
    if let Some(t) = form.table(path) {
        return format!("таблица: {} строк", t.row_count());
    }
    if let Some(v) = form.get(path) {
        return remove_1c::forms::object_form::value_display(v);
    }
    if let Some(last) = path.rsplit('.').next() {
        if let Some(t) = form.table(last) {
            return format!("таблица: {} строк", t.row_count());
        }
        if let Some(v) = form.get(last) {
            return remove_1c::forms::object_form::value_display(v);
        }
    }
    "—".to_string()
}

/// Draws the managed form window of a report/data processor: title, command
/// bar of executable form commands, buttons for every module procedure,
/// messages/errors, result table with a button to open the existing report
/// preview/export window, form attributes and normalized layout elements.
fn draw_report_form_window(
    ctx: &egui::Context,
    page: &EntObjectPage,
    form: &mut remove_1c::forms::ObjectForm,
    db: &mut Db,
) -> ReportFormWindowOutcome {
    const ERROR_COLOR: egui::Color32 = egui::Color32::from_rgb(0xB0, 0x20, 0x20);
    enum Pending {
        Command(String),
        Procedure(String),
        Dcs {
            template: String,
            variant: Option<usize>,
            params: std::collections::BTreeMap<String, Value>,
        },
    }
    let mut outcome = ReportFormWindowOutcome::default();
    let mut keep_open = true;
    let mut close_clicked = false;
    let dcs_templates = dcs_form_meta(form, db);
    for meta in &dcs_templates {
        form.dcs_selected_variants
            .entry(meta.name.clone())
            .or_insert(0);
        for parameter in &meta.parameters {
            let key = format!("{}::{}", meta.name, parameter.name);
            form.dcs_parameter_inputs.entry(key).or_insert_with(|| {
                remove_1c::query::dcs::dcs_parameter_default_text(parameter)
            });
        }
    }
    let title = form.window_title();
    egui::Window::new(format!("Форма — {}", title))
        .id(egui::Id::unique("ent_report_form_window"))
        .collapsible(true)
        .resizable(true)
        .default_size([820.0, 600.0])
        .min_size([460.0, 300.0])
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .open(&mut keep_open)
        .show(ctx, |ui| {
            let mut pending: Option<Pending> = None;
            ui.heading(&title);
            ui.horizontal(|ui| {
                ui.label(format!(
                    "Объект: {} «{}» ({})",
                    page.kind.label(),
                    page.name,
                    page.title
                ));
                if form.default_form {
                    ui.label(egui::RichText::new("форма по умолчанию").weak());
                } else if let Some(name) = &form.form_name {
                    ui.label(egui::RichText::new(format!("форма: {}", name)).weak());
                }
            });
            if let Some(err) = &form.open_error {
                ui.colored_label(ERROR_COLOR, format!("Ошибка открытия: {}", err));
            }
            if let Some(err) = &form.model.module_error {
                ui.colored_label(ERROR_COLOR, format!("Модуль формы: {}", err));
            }
            ui.separator();
            let has_dcs_settings = dcs_templates
                .iter()
                .any(|meta| meta.variants.len() > 1 || !meta.parameters.is_empty());
            if has_dcs_settings {
                ui.label(
                    egui::RichText::new("Настройки СКД").strong(),
                );
                for meta in &dcs_templates {
                    if meta.variants.len() <= 1 && meta.parameters.is_empty() {
                        continue;
                    }
                    ui.horizontal_wrapped(|ui| {
                        if dcs_templates.len() > 1 || meta.variants.len() > 1 || !meta.parameters.is_empty() {
                            ui.label(format!("{}:", meta.name));
                        }
                        if meta.variants.len() > 1 {
                            let current = form
                                .dcs_selected_variants
                                .get(&meta.name)
                                .copied()
                                .unwrap_or(0)
                                .min(meta.variants.len() - 1);
                            let selected = meta
                                .variants
                                .get(current)
                                .cloned()
                                .unwrap_or_else(|| format!("Вариант {}", current + 1));
                            egui::ComboBox::from_id_salt(format!(
                                "ent_dcs_variant_{}",
                                meta.name
                            ))
                            .selected_text(selected)
                            .show_ui(ui, |ui| {
                                for (index, variant_name) in meta.variants.iter().enumerate()
                                {
                                    if ui
                                        .selectable_label(index == current, variant_name)
                                        .clicked()
                                    {
                                        form.dcs_selected_variants
                                            .insert(meta.name.clone(), index);
                                    }
                                }
                            });
                        }
                        for parameter in &meta.parameters {
                            let key = format!("{}::{}", meta.name, parameter.name);
                            let label = parameter
                                .title
                                .clone()
                                .filter(|title| !title.trim().is_empty())
                                .unwrap_or_else(|| parameter.name.clone());
                            ui.label(label);
                            let input = form
                                .dcs_parameter_inputs
                                .entry(key)
                                .or_insert_with(|| {
                                    remove_1c::query::dcs::dcs_parameter_default_text(
                                        parameter,
                                    )
                                });
                            ui.add(egui::TextEdit::singleline(input).desired_width(110.0));
                        }
                    });
                }
                ui.separator();
            }
            let commands = form.executable_commands();
            ui.horizontal_wrapped(|ui| {
                if commands.is_empty() {
                    ui.label(egui::RichText::new("Команд формы нет").weak());
                }
                for cmd in &commands {
                    let label = if cmd.title.trim().is_empty() {
                        cmd.name.clone()
                    } else {
                        cmd.title.clone()
                    };
                    if ui.button(label).clicked() {
                        pending = Some(Pending::Command(cmd.action.clone()));
                    }
                }
                for meta in &dcs_templates {
                    let label = if dcs_templates.len() == 1 {
                        "Сформировать".to_string()
                    } else {
                        format!("Сформировать «{}»", meta.name)
                    };
                    if ui.button(label).clicked() {
                        let variant_index = form
                            .dcs_selected_variants
                            .get(&meta.name)
                            .copied()
                            .unwrap_or(0)
                            .min(meta.variants.len().saturating_sub(1));
                        let params = dcs_form_params(form, meta);
                        pending = Some(Pending::Dcs {
                            template: meta.name.clone(),
                            variant: if meta.variants.len() > 1 {
                                Some(variant_index)
                            } else {
                                None
                            },
                            params,
                        });
                    }
                }
                if ui.button("Закрыть форму").clicked() {
                    close_clicked = true;
                }
            });
            egui::ScrollArea::vertical()
                .id_salt("ent_report_form_body")
                .max_height(500.0)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if !form.procedures.is_empty() {
                        ui.label(
                            egui::RichText::new(format!(
                                "Процедуры модуля ({})",
                                form.procedures.len()
                            ))
                            .strong(),
                        );
                        ui.horizontal_wrapped(|ui| {
                            for p in form.procedures.iter().take(100) {
                                if ui.button(format!("▷ {}", p.name)).clicked() {
                                    pending = Some(Pending::Procedure(p.name.clone()));
                                }
                            }
                        });
                        if form.procedures.len() > 100 {
                            ui.label(
                                egui::RichText::new(format!(
                                    "… ещё {} процедур",
                                    form.procedures.len() - 100
                                ))
                                .weak(),
                            );
                        }
                        ui.separator();
                    }
                    if let Some(req) = pending.take() {
                        match req {
                            Pending::Command(action) => {
                                let _ = form.apply_command(&action, db);
                            }
                            Pending::Procedure(name) => {
                                let _ = form.run_procedure(db, &name);
                            }
                            Pending::Dcs {
                                template,
                                variant,
                                params,
                            } => {
                                let _ = form.run_data_composition_with(
                                    db,
                                    Some(&template),
                                    variant,
                                    &params,
                                );
                            }
                        }
                        outcome.persist = true;
                    }
                    if form.closed {
                        close_clicked = true;
                    }
                    if let Some(err) = &form.last_error {
                        ui.colored_label(ERROR_COLOR, format!("Ошибка: {}", err));
                    }
                    ui.label(
                        egui::RichText::new(format!("Сообщения ({}):", form.messages.len()))
                            .strong(),
                    );
                    if form.messages.is_empty() {
                        ui.label(egui::RichText::new("Сообщений нет").weak());
                    } else {
                        let skip = form.messages.len().saturating_sub(40);
                        if skip > 0 {
                            ui.label(
                                egui::RichText::new(format!("… ещё {} сообщений", skip)).weak(),
                            );
                        }
                        for message in form.messages.iter().skip(skip) {
                            ui.label(message);
                        }
                    }
                    if let Some(table) = form.result_table.clone() {
                        ui.separator();
                        let styled = form.result_styled.clone();
                        let visible_cols = styled
                            .as_ref()
                            .map(|s| s.appearance.visible_columns().len())
                            .unwrap_or_else(|| report_table_cols(&table));
                        let visible_rows = styled
                            .as_ref()
                            .map(|s| s.appearance.visible_rows().len())
                            .unwrap_or_else(|| table.row_count());
                        let source = form.result_source.clone().unwrap_or_default();
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                egui::RichText::new(format!(
                                    "Результат{}: строк {}, колонок {}",
                                    if source.is_empty() {
                                        String::new()
                                    } else {
                                        format!(" ({})", source)
                                    },
                                    visible_rows,
                                    visible_cols
                                ))
                                .strong(),
                            );
                            if ui.button("Открыть предпросмотр отчёта").clicked() {
                                let preview_title = format!("{} — {}", page.title, title);
                                let preview_table =
                                    form.visible_result_table().unwrap_or_else(|| table.clone());
                                outcome.preview = Some((preview_title, preview_table));
                            }
                            if ui.button("Сохранить CSV…").clicked() {
                                outcome.export = Some(ReportExportFormat::Csv);
                            }
                            if ui.button("Сохранить HTML…").clicked() {
                                outcome.export = Some(ReportExportFormat::Html);
                            }
                            if ui.button("Сохранить XML (Excel)…").clicked() {
                                outcome.export = Some(ReportExportFormat::SpreadsheetXml);
                            }
                        });
                        if let Some(styled) = &styled {
                            render_styled_report_table(ui, styled, "result", 12);
                        } else {
                            render_report_table(ui, &table, "result", 12);
                        }
                    }
                    ui.separator();
                    let attr_names = form.attribute_names();
                    ui.label(
                        egui::RichText::new(format!("Реквизиты формы ({})", attr_names.len()))
                            .strong(),
                    );
                    if attr_names.is_empty() {
                        ui.label(egui::RichText::new("Реквизиты не заданы").weak());
                    } else {
                        let shown = attr_names.len().min(80);
                        egui::Grid::new("ent_report_form_attributes")
                            .striped(true)
                            .min_col_width(80.0)
                            .show(ui, |ui| {
                                ui.strong("Реквизит");
                                ui.strong("Значение");
                                ui.end_row();
                                for name in attr_names.iter().take(shown) {
                                    ui.label(name);
                                    if let Some(t) = form.table(name) {
                                        ui.label(format!(
                                            "Таблица: {} строк × {} колонок",
                                            t.row_count(),
                                            report_table_cols(t)
                                        ));
                                    } else {
                                        let text = form
                                            .get(name)
                                            .map(remove_1c::forms::object_form::value_display)
                                            .unwrap_or_else(|| "Неопределено".to_string());
                                        ui.label(text);
                                    }
                                    ui.end_row();
                                }
                            });
                        if attr_names.len() > shown {
                            ui.label(
                                egui::RichText::new(format!(
                                    "… ещё {} реквизитов",
                                    attr_names.len() - shown
                                ))
                                .weak(),
                            );
                        }
                    }
                    if !form.parameters.is_empty() {
                        ui.separator();
                        ui.label(
                            egui::RichText::new(format!(
                                "Параметры формы ({})",
                                form.parameters.len()
                            ))
                            .strong(),
                        );
                        egui::Grid::new("ent_report_form_parameters")
                            .striped(true)
                            .min_col_width(80.0)
                            .show(ui, |ui| {
                                ui.strong("Параметр");
                                ui.strong("Значение");
                                ui.end_row();
                                for (name, value) in form.parameters.iter() {
                                    ui.label(name);
                                    ui.label(remove_1c::forms::object_form::value_display(value));
                                    ui.end_row();
                                }
                            });
                    }
                    ui.separator();
                    let elements = form.model.visible_elements();
                    let total_elements = elements.len();
                    ui.label(
                        egui::RichText::new(format!("Элементы формы ({})", total_elements))
                            .strong(),
                    );
                    if total_elements == 0 {
                        ui.label(egui::RichText::new("Элементы формы не заданы").weak());
                    }
                    let mut table_seq = 0usize;
                    for element in elements.into_iter().take(80) {
                        match element.kind {
                            ElementKind::Label => {
                                if !element.title.trim().is_empty() {
                                    ui.label(&element.title);
                                }
                            }
                            ElementKind::Button => {}
                            ElementKind::Table => {
                                table_seq += 1;
                                let caption = if element.title.trim().is_empty() {
                                    &element.name
                                } else {
                                    &element.title
                                };
                                ui.label(egui::RichText::new(caption).strong());
                                let table = form
                                    .table(&element.data_path)
                                    .or_else(|| form.table(&element.name))
                                    .cloned();
                                if let Some(table) = table {
                                    render_report_table(
                                        ui,
                                        &table,
                                        &format!("elem_{}", table_seq),
                                        5,
                                    );
                                } else {
                                    let cols: Vec<String> = element
                                        .children
                                        .iter()
                                        .map(|c| {
                                            if c.title.trim().is_empty() {
                                                c.name.clone()
                                            } else {
                                                c.title.clone()
                                            }
                                        })
                                        .collect();
                                    if !cols.is_empty() {
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "Колонки: {}",
                                                cols.join(", ")
                                            ))
                                            .weak(),
                                        );
                                    }
                                    ui.label(
                                        egui::RichText::new("Нет данных таблицы").weak(),
                                    );
                                }
                            }
                            _ => {
                                let caption = if element.title.trim().is_empty() {
                                    element.name.clone()
                                } else {
                                    element.title.clone()
                                };
                                let value =
                                    report_form_element_value(form, &element.data_path);
                                let marker = if element.kind == ElementKind::CheckBox {
                                    "☑"
                                } else {
                                    "•"
                                };
                                ui.label(format!("{} {}: {}", marker, caption, value));
                            }
                        }
                    }
                    if total_elements > 80 {
                        ui.label(
                            egui::RichText::new(format!(
                                "… ещё {} элементов",
                                total_elements - 80
                            ))
                            .weak(),
                        );
                    }
                });
        });
    if !keep_open || close_clicked {
        outcome.close = true;
    }
    outcome
}

#[cfg(test)]
mod dcs_ui_tests {
    use super::*;

    fn collect_texts(shape: &egui::Shape, out: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(text) => out.push(text.galley.text().to_string()),
            egui::Shape::Vec(shapes) => {
                for shape in shapes {
                    collect_texts(shape, out);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn dcs_form_window_paints_variant_and_parameter_controls() {
        let schema_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<SchemaFile xmlns="" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <dataCompositionSchema xmlns="http://v8.1c.ru/8.1/data-composition-system/schema">
    <dataSet xsi:type="DataSetQuery">
      <name>Набор</name>
      <field xsi:type="DataSetFieldField"><dataPath>Наименование</dataPath><field>Наименование</field></field>
      <field xsi:type="DataSetFieldField"><dataPath>Цена</dataPath><field>Цена</field></field>
      <query>ВЫБРАТЬ Наименование, Цена ИЗ Номенклатура ГДЕ Цена &gt;= &amp;МинЦена</query>
    </dataSet>
    <parameter>
      <name>МинЦена</name>
      <title xmlns:d4p1="http://v8.1c.ru/8.1/data/core" xsi:type="d4p1:LocalStringType">
        <d4p1:item><d4p1:lang>ru</d4p1:lang><d4p1:content>Минимальная цена</d4p1:content></d4p1:item>
      </title>
      <value xsi:type="xs:decimal">50</value>
    </parameter>
    <settingsVariant><name xmlns="http://v8.1c.ru/8.1/data-composition-system/settings">Основной</name></settingsVariant>
    <settingsVariant><name xmlns="http://v8.1c.ru/8.1/data-composition-system/settings">Дорогие</name></settingsVariant>
  </dataCompositionSchema>
</SchemaFile>"#;
        let settings = r#"<Settings xmlns="http://v8.1c.ru/8.1/data-composition-system/settings" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <selection>
    <item xsi:type="SelectedItemField"><field>Наименование</field></item>
    <item xsi:type="SelectedItemField"><field>Цена</field></item>
  </selection>
</Settings>"#;
        let mut config = remove_1c::meta::demo::demo_configuration();
        config.objects.push(remove_1c::meta::MetadataObject {
            name: "ОтчетГуиСКД".into(),
            synonym: "Отчёт ГУИ СКД".into(),
            kind: remove_1c::meta::ObjectKind::Report,
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
            forms: Vec::new(),
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        });
        config.object_extras.insert(
            "ОтчетГуиСКД".into(),
            remove_1c::meta::ObjectExtras {
                dcs_templates: vec![remove_1c::meta::DcsTemplateDef {
                    guid: "eeeeeeee-0000-0000-0000-000000000099".into(),
                    name: "СхемаГуи".into(),
                    synonym: "Схема ГУИ".into(),
                    schema_xml: Some(schema_xml.into()),
                    settings_xml: vec![settings.into(), settings.into()],
                }],
                ..Default::default()
            },
        );
        let mut db = Db::new(config);
        let item = db
            .create_catalog_item("Номенклатура", "", "Товар")
            .unwrap();
        db.catalog_item_mut("Номенклатура", &item.key)
            .unwrap()
            .attrs
            .insert("Цена".into(), Value::Number(200.0));
        let mut form =
            remove_1c::forms::ObjectForm::open(&mut db, "ОтчетГуиСКД", None).unwrap();
        let meta = dcs_form_meta(&form, &db);
        assert_eq!(meta.len(), 1);
        assert_eq!(meta[0].variants, vec!["Основной", "Дорогие"]);
        assert_eq!(meta[0].parameters.len(), 1);
        assert_eq!(
            remove_1c::query::dcs::dcs_parameter_default_text(&meta[0].parameters[0]),
            "50"
        );
        for parameter in &meta[0].parameters {
            form.dcs_parameter_inputs.insert(
                format!("{}::{}", meta[0].name, parameter.name),
                "150".into(),
            );
        }
        let params = dcs_form_params(&form, &meta[0]);
        assert_eq!(params.get("МинЦена"), Some(&Value::Number(150.0)));
        form.dcs_selected_variants
            .insert(meta[0].name.clone(), 1);

        let page = EntObjectPage {
            name: "ОтчетГуиСКД".into(),
            title: "Отчёт ГУИ СКД".into(),
            kind: EntItemKind::Report,
            section_title: "Отчёты".into(),
            selected_form: None,
        };
        let ctx = egui::Context::default();
        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1200.0, 700.0));
        let mut texts = Vec::new();
        for _ in 0..2 {
            let mut output = ctx.run_pass(
                egui::RawInput {
                    screen_rect: Some(rect),
                    ..Default::default()
                },
                |ctx| {
                    let _ = draw_report_form_window(ctx, &page, &mut form, &mut db);
                },
            );
            texts.clear();
            for clipped in &output.shapes {
                collect_texts(&clipped.shape, &mut texts);
            }
            output.textures_delta.clear();
        }
        assert!(texts.iter().any(|t| t.contains("Дорогие")), "{:?}", texts);
        assert!(texts.iter().any(|t| t.contains("Минимальная цена")), "{:?}", texts);
        assert!(texts.iter().any(|t| t == "Сформировать"), "{:?}", texts);
        assert!(texts.iter().any(|t| t.contains("Настройки СКД")), "{:?}", texts);

        form.run_data_composition_with(
            &mut db,
            Some(&meta[0].name),
            Some(1),
            &params,
        )
        .expect("run DCS with selected variant and parameter");
        let table = form.result_table.as_ref().expect("result table");
        assert_eq!(table.columns, vec!["Наименование", "Цена"]);
        assert_eq!(table.rows, vec![vec!["Товар".to_string(), "200".to_string()]]);
    }
}
