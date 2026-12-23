//! Report/list preview and export window for the enterprise UI.
//!
//! Lists (`docList`, `catalogList`, `registerList`) and item forms build a
//! [`ReportTable`] from the currently visible data (respecting search filters
//! and the "marked only" catalog filter). The preview is drawn as an egui
//! window above the painted 1C shell and can save the table as CSV or HTML via
//! [`ReportTable::save_csv`] / [`ReportTable::save_html`].
//!
//! The preview state lives in a thread-local instead of `App` so that the
//! enterprise screens (and tests) can open/close it without touching the
//! shared `App::blank` initializer in `app_lifecycle.rs`.

use super::list_column_specs;
use remove_1c::core::Value;
use remove_1c::forms::{ItemForm, ListForm, ListRow};
use remove_1c::report::{presentation, ReportTable};
use eframe::egui;
use std::cell::RefCell;
use std::path::{Path, PathBuf};

/// Preview state shown in the modal report window.
#[derive(Clone)]
pub(super) struct ReportPreview {
    pub title: String,
    pub table: ReportTable,
    /// Directory where CSV/HTML exports are written by the preview buttons.
    pub dir: PathBuf,
    /// Last export result: `(is_error, message)`.
    pub status: Option<(bool, String)>,
}

impl ReportPreview {
    pub(super) fn new(title: String, table: ReportTable, dir: PathBuf) -> Self {
        Self {
            title,
            table,
            dir,
            status: None,
        }
    }
}

thread_local! {
    static PREVIEW: RefCell<Option<ReportPreview>> = const { RefCell::new(None) };
}

/// Default directory for exported lists: `REMOVE1C_REPORT_DIR` when set,
/// otherwise the caller-provided work/current directory.
pub(super) fn export_dir_with_override(fallback: PathBuf) -> PathBuf {
    std::env::var("REMOVE1C_REPORT_DIR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or(fallback)
}

/// Opens the preview window with an explicit export directory.
pub(super) fn open_with_dir(title: impl Into<String>, table: ReportTable, dir: PathBuf) {
    let title = title.into();
    PREVIEW.with(|slot| {
        *slot.borrow_mut() = Some(ReportPreview::new(title, table, dir));
    });
}

/// Opens the preview window using the default export directory.
#[allow(dead_code)]
pub(super) fn open(title: impl Into<String>, table: ReportTable) {
    let dir = std::env::current_dir().unwrap_or_else(|_| std::env::temp_dir());
    open_with_dir(title, table, export_dir_with_override(dir));
}

pub(super) fn is_open() -> bool {
    PREVIEW.with(|slot| slot.borrow().is_some())
}

pub(super) fn close() {
    PREVIEW.with(|slot| {
        *slot.borrow_mut() = None;
    });
}

/// Current preview contents (title and table), if the window is open.
#[allow(dead_code)]
pub(super) fn current() -> Option<(String, ReportTable)> {
    PREVIEW.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|st| (st.title.clone(), st.table.clone()))
    })
}

/// Current preview state including export directory (for tests / inspection).
#[allow(dead_code)]
pub(super) fn current_state() -> Option<ReportPreview> {
    PREVIEW.with(|slot| slot.borrow().clone())
}

fn take_state() -> Option<ReportPreview> {
    PREVIEW.with(|slot| slot.borrow_mut().take())
}

fn put_state(state: ReportPreview) {
    PREVIEW.with(|slot| {
        *slot.borrow_mut() = Some(state);
    });
}

/// Converts one list row cell to its 1C text presentation.
pub(super) fn list_cell_text(row: &ListRow, column: &str) -> String {
    if let Some((_, value)) = row
        .values
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(column))
    {
        return presentation(value);
    }
    let lower = column.to_lowercase();
    let fallback = match lower.as_str() {
        "код" | "code" | "key" | "номер" | "number" => Some(Value::String(row.key.clone())),
        "наименование" | "description" | "комментарий" | "comment" => {
            Some(Value::String(row.description.clone()))
        }
        "дата" | "date" => Some(Value::Date(row.date.clone())),
        "проведен" | "posted" => Some(Value::Bool(row.posted)),
        "пометкаудаления" | "deletionmark" | "marked" => Some(Value::Bool(row.marked)),
        _ => None,
    };
    match fallback {
        Some(v) => presentation(&v),
        None => {
            // Nested layout path (`Список.Контрагент.ИНН`): try the last segment.
            match lower.rsplit_once('.') {
                Some((_, suffix)) if suffix != lower => list_cell_text(row, suffix),
                _ => String::new(),
            }
        }
    }
}

/// Builds a report table from the given list rows (indices into `list.rows`)
/// using the list form's real display columns and layout titles.
/// Extra page-layout CSS appended to the HTML export: A4 page margins, the
/// table header repeated on every printed page and rows kept intact across
/// page breaks.
pub(super) const PRINT_LAYOUT_CSS: &str = "@page{size:A4;margin:12mm}\
body{padding:12px}\
thead{display:table-header-group}\
tr{break-inside:avoid;page-break-inside:avoid}\
@media print{body{padding:0}}\n";

/// Renders the preview table as a standalone HTML document with `title`
/// (heading + `<title>`) and print/page-layout CSS for browser printing.
pub(super) fn html_document(title: &str, table: &ReportTable) -> String {
    let base = table.to_html_with_title(title);
    base.replacen("</style>", &format!("{}</style>", PRINT_LAYOUT_CSS), 1)
}

pub(super) fn table_from_list_rows(list: &ListForm, indices: &[usize]) -> ReportTable {
    let specs = list_column_specs(&list.model);
    let mut table = ReportTable::with_columns(
        specs
            .iter()
            .map(|column| column.header().to_string()),
    );
    for &idx in indices {
        if list.rows.get(idx).is_none() || !list.row_visible(idx) {
            continue;
        }
        table.rows.push(
            specs
                .iter()
                .map(|column| {
                    if !list.cell_visible(idx, column) {
                        return String::new();
                    }
                    // Uses the runtime presentation plus conditional appearance
                    // (`Текст`/`Текст = поле`/`Формат`) so the printed list
                    // matches the rows and cells shown on screen.
                    list.cell_display_text(idx, column)
                })
                .collect(),
        );
    }
    table
}

/// Builds a "Реквизит / Значение" table from an item form's header fields.
pub(super) fn table_from_item_fields(item: &ItemForm) -> ReportTable {
    let mut table = ReportTable::with_columns(["Реквизит", "Значение"]);
    let is_doc = item.model.object_kind == remove_1c::meta::ObjectKind::Document;
    if is_doc {
        table.push_row(["Номер", item.number.as_str()]);
        table.push_row(["Дата", item.date.as_str()]);
        table.push_row(["Проведен", if item.posted { "Да" } else { "Нет" }]);
    }
    for (name, value) in &item.fields {
        let text = presentation(value);
        table.push_row([name.as_str(), text.as_str()]);
    }
    for (section, rows) in &item.tables {
        let label = format!("{} (строк)", section);
        let count = rows.len().to_string();
        table.push_row([label.as_str(), count.as_str()]);
    }
    table
}

/// Columns of a tabular section: row keys when rows exist, otherwise the
/// metadata attributes so an empty section still renders its header.
pub(super) fn table_section_columns(
    item: &ItemForm,
    db: &remove_1c::core::Db,
    section: &str,
) -> Vec<String> {
    if let Some(rows) = item.tables.get(section) {
        if let Some(first) = rows.first() {
            if !first.is_empty() {
                return first.keys().map(|k| k.to_string()).collect();
            }
        }
    }
    db.config
        .object(&item.object)
        .and_then(|obj| obj.tabular_section(section))
        .map(|ts| ts.attributes.iter().map(|a| a.name.clone()).collect())
        .unwrap_or_default()
}

/// Builds a report table from one tabular section of an item form.
pub(super) fn table_from_tabular_section(
    item: &ItemForm,
    db: &remove_1c::core::Db,
    section: &str,
) -> ReportTable {
    let columns = table_section_columns(item, db, section);
    let mut table = ReportTable::with_columns(columns.iter().cloned());
    if let Some(rows) = item.tables.get(section) {
        for row in rows {
            table.rows.push(
                columns
                    .iter()
                    .map(|c| {
                        row.get(c)
                            .map(presentation)
                            .or_else(|| {
                                row.iter()
                                    .find(|(k, _)| k.eq_ignore_ascii_case(c))
                                    .map(|(_, v)| presentation(v))
                            })
                            .unwrap_or_default()
                    })
                    .collect(),
            );
        }
    }
    table
}

/// Sanitizes a report title into a safe file stem.
pub(super) fn sanitize_file_stem(title: &str) -> String {
    let mut out = String::new();
    for ch in title.trim().chars() {
        let ok = ch.is_alphanumeric() || ch == '_' || ch == '-';
        if ok {
            out.push(ch);
        } else if ch.is_whitespace() || matches!(ch, '.' | ',' | ':' | ';' | '/' | '\\') {
            if !out.ends_with('_') {
                out.push('_');
            }
        }
    }
    let trimmed = out.trim_matches('_').to_string();
    if trimmed.is_empty() {
        "report".to_string()
    } else {
        trimmed
    }
}

fn unique_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let mut candidate = dir.join(format!("{}.{}", stem, ext));
    let mut n = 2;
    while candidate.exists() {
        candidate = dir.join(format!("{}_{}.{}", stem, n, ext));
        n += 1;
    }
    candidate
}

/// Writes `table` as CSV into `dir` and returns the written path.
pub(super) fn write_csv(
    dir: &Path,
    title: &str,
    table: &ReportTable,
) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = unique_path(dir, &sanitize_file_stem(title), "csv");
    table.save_csv(&path)?;
    Ok(path)
}

/// Writes `table` as HTML into `dir` and returns the written path.
pub(super) fn write_html(
    dir: &Path,
    title: &str,
    table: &ReportTable,
) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = unique_path(dir, &sanitize_file_stem(title), "html");
    std::fs::write(&path, html_document(title, table))?;
    Ok(path)
}

/// Writes `table` as a SpreadsheetML 2003 XML workbook (`.xml`) into `dir`
/// and returns the written path. The sheet name is derived from `title`.
pub(super) fn write_spreadsheet_xml(
    dir: &Path,
    title: &str,
    table: &ReportTable,
) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = unique_path(dir, &sanitize_file_stem(title), "xml");
    table.save_spreadsheet_xml_with_sheet_name(&path, title)?;
    Ok(path)
}

fn save_state_csv(state: &mut ReportPreview) -> Result<PathBuf, String> {
    match write_csv(&state.dir, &state.title, &state.table) {
        Ok(path) => {
            let msg = format!("Сохранено: {}", path.display());
            state.status = Some((false, msg));
            Ok(path)
        }
        Err(e) => {
            let msg = format!("Не удалось сохранить CSV: {}", e);
            state.status = Some((true, msg.clone()));
            Err(msg)
        }
    }
}

fn save_state_html(state: &mut ReportPreview) -> Result<PathBuf, String> {
    match write_html(&state.dir, &state.title, &state.table) {
        Ok(path) => {
            let msg = format!("Сохранено: {}", path.display());
            state.status = Some((false, msg));
            Ok(path)
        }
        Err(e) => {
            let msg = format!("Не удалось сохранить HTML: {}", e);
            state.status = Some((true, msg.clone()));
            Err(msg)
        }
    }
}

fn save_state_spreadsheet_xml(state: &mut ReportPreview) -> Result<PathBuf, String> {
    match write_spreadsheet_xml(&state.dir, &state.title, &state.table) {
        Ok(path) => {
            let msg = format!("Сохранено: {}", path.display());
            state.status = Some((false, msg));
            Ok(path)
        }
        Err(e) => {
            let msg = format!("Не удалось сохранить XML: {}", e);
            state.status = Some((true, msg.clone()));
            Err(msg)
        }
    }
}

/// Saves the currently open preview as CSV into its export directory.
#[allow(dead_code)]
pub(super) fn save_current_csv() -> Result<PathBuf, String> {
    let mut state = take_state().ok_or_else(|| "предпросмотр не открыт".to_string())?;
    let result = save_state_csv(&mut state);
    put_state(state);
    result
}

/// Saves the currently open preview as HTML into its export directory.
#[allow(dead_code)]
pub(super) fn save_current_html() -> Result<PathBuf, String> {
    let mut state = take_state().ok_or_else(|| "предпросмотр не открыт".to_string())?;
    let result = save_state_html(&mut state);
    put_state(state);
    result
}

/// Saves the currently open preview as a SpreadsheetML 2003 XML workbook.
#[allow(dead_code)]
pub(super) fn save_current_spreadsheet_xml() -> Result<PathBuf, String> {
    let mut state = take_state().ok_or_else(|| "предпросмотр не открыт".to_string())?;
    let result = save_state_spreadsheet_xml(&mut state);
    put_state(state);
    result
}

/// Draws the modal report preview window above the enterprise shell.
pub(super) fn draw(ctx: &egui::Context) {
    let Some(mut state) = take_state() else {
        return;
    };
    let mut keep = true;
    let mut close_clicked = false;
    egui::Window::new("Предпросмотр отчёта")
        .collapsible(false)
        .resizable(true)
        .default_size([760.0, 520.0])
        .min_size([420.0, 280.0])
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .open(&mut keep)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading(&state.title);
            });
            ui.label(format!(
                "Строк: {}   Колонок: {}",
                state.table.row_count(),
                state.table.columns.len()
            ));
            ui.separator();
            let reserve = 96.0;
            let scroll_h = (ui.available_height() - reserve).max(120.0);
            egui::ScrollArea::both()
                .max_height(scroll_h)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    egui::Grid::new("report_preview_grid")
                        .striped(true)
                        .min_col_width(60.0)
                        .show(ui, |ui| {
                            for col in &state.table.columns {
                                ui.strong(col);
                            }
                            ui.end_row();
                            for row in &state.table.rows {
                                for i in 0..state.table.columns.len().max(row.len()) {
                                    ui.label(row.get(i).map(String::as_str).unwrap_or(""));
                                }
                                ui.end_row();
                            }
                        });
                    if state.table.rows.is_empty() {
                        ui.label("Список пуст");
                    }
                });
            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("Сохранить CSV…").clicked() {
                    let _ = save_state_csv(&mut state);
                }
                if ui.button("Сохранить HTML…").clicked() {
                    let _ = save_state_html(&mut state);
                }
                if ui.button("Сохранить XML (Excel)…").clicked() {
                    let _ = save_state_spreadsheet_xml(&mut state);
                }
                if ui.button("Закрыть").clicked() {
                    close_clicked = true;
                }
            });
            if let Some((is_err, msg)) = &state.status {
                let color = if *is_err {
                    egui::Color32::from_rgb(0xB0, 0x20, 0x20)
                } else {
                    egui::Color32::from_rgb(0x1A, 0x64, 0xC8)
                };
                ui.colored_label(color, msg);
            }
        });
    if keep && !close_clicked {
        put_state(state);
    }
}

/// Pressing Esc while the preview is open closes it.
pub(super) fn handle_escape(ctx: &egui::Context) -> bool {
    if !is_open() {
        return false;
    }
    let events = ctx.input(|i| i.events.clone());
    for ev in events {
        if let egui::Event::Key {
            key: egui::Key::Escape,
            pressed: true,
            ..
        } = ev
        {
            close();
            break;
        }
    }
    true
}
