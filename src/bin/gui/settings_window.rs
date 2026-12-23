//! «Настройки хранилища и памяти» — egui window over [`StorageSettings`].
//!
//! Accessible from the configurator menu «Администрирование», the enterprise
//! shell ☰ menu and the global shortcut Ctrl+Shift+M. The window edits the
//! same fields as `storage.ini` / `REMOVE1C_*` environment variables, validates
//! them with [`StorageSettings::validate`], saves the INI file atomically via
//! [`remove_1c::core::storage::save_ini_file`] and applies the result with
//! `set_storage_settings`.
//!
//! The window state lives in a thread-local (like `report_ui`) so it can be
//! opened from menus and unit tests without adding fields to `App`.

use eframe::egui;
use remove_1c::core::mem::MIB;
use remove_1c::core::storage::{
    ini_path, save_ini_file, set_storage_settings, storage_settings, MemoryPressure, MemoryStatus,
    StorageMode, StorageSettings,
};
use std::cell::RefCell;
use std::path::{Path, PathBuf};

pub(super) const WINDOW_TITLE: &str = "Настройки хранилища и памяти";
pub(super) const MENU_LABEL: &str = "Настройки хранилища и памяти";
pub(super) const SHORTCUT_HINT: &str = "Ctrl+Shift+M";
pub(super) const WINDOW_ID: &str = "remove1c_storage_settings_window";

const ERROR_COLOR: egui::Color32 = egui::Color32::from_rgb(0xB0, 0x20, 0x20);
const OK_COLOR: egui::Color32 = egui::Color32::from_rgb(0x1A, 0x64, 0xC8);

/// All storage modes in the order shown in the mode selector.
pub(super) const ALL_MODES: [StorageMode; 4] = [
    StorageMode::Auto,
    StorageMode::Memory,
    StorageMode::Hybrid,
    StorageMode::Disk,
];

/// Human-readable mode label (canonical name in parentheses).
pub(super) fn mode_label(mode: StorageMode) -> &'static str {
    match mode {
        StorageMode::Auto => "Авто (auto)",
        StorageMode::Memory => "Память (memory)",
        StorageMode::Hybrid => "Гибрид (hybrid)",
        StorageMode::Disk => "Диск (disk)",
    }
}

/// Human-readable memory pressure label.
pub(super) fn pressure_label(pressure: MemoryPressure) -> &'static str {
    match pressure {
        MemoryPressure::Ok => "В норме (Ok)",
        MemoryPressure::SoftLimit => "Мягкий лимит (SoftLimit)",
        MemoryPressure::HardLimit => "Жёсткий лимит (HardLimit)",
    }
}

/// Editable field a validation error belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SettingsField {
    MemoryLimit,
    MemoryHardLimit,
    PageCache,
    RawCache,
    CacheMax,
    CacheDir,
    General,
}

/// One inline validation error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FieldError {
    pub field: SettingsField,
    pub message: String,
}

/// Text buffers of the settings form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SettingsFields {
    pub mode: StorageMode,
    pub memory_limit_mb: String,
    pub memory_hard_limit_mb: String,
    pub page_cache_mb: String,
    pub raw_cache_mb: String,
    pub cache_max_mb: String,
    pub cache_dir: String,
    pub forms_cache: bool,
    pub cache_compression: bool,
}

impl Default for SettingsFields {
    fn default() -> Self {
        Self::from_settings(&StorageSettings::default())
    }
}

impl SettingsFields {
    /// Fill the form from validated settings.
    pub(super) fn from_settings(settings: &StorageSettings) -> Self {
        SettingsFields {
            mode: settings.mode,
            memory_limit_mb: settings.memory_limit_mb.to_string(),
            memory_hard_limit_mb: settings.memory_hard_limit_mb.to_string(),
            page_cache_mb: settings.page_cache_mb.to_string(),
            raw_cache_mb: settings.raw_cache_mb.to_string(),
            cache_max_mb: settings.cache_max_mb.to_string(),
            cache_dir: settings.cache_dir.display().to_string(),
            forms_cache: settings.forms_cache,
            cache_compression: settings.cache_compression,
        }
    }

    /// Parse and validate the form into [`StorageSettings`]. All field errors
    /// are returned together so the window can show every problem inline.
    pub(super) fn to_settings(&self) -> Result<StorageSettings, Vec<FieldError>> {
        let mut errors = Vec::new();
        let memory_limit_mb =
            parse_mb_field(SettingsField::MemoryLimit, "memory_limit_mb", &self.memory_limit_mb, &mut errors);
        let memory_hard_limit_mb = parse_mb_field(
            SettingsField::MemoryHardLimit,
            "memory_hard_limit_mb",
            &self.memory_hard_limit_mb,
            &mut errors,
        );
        let page_cache_mb =
            parse_mb_field(SettingsField::PageCache, "page_cache_mb", &self.page_cache_mb, &mut errors);
        let raw_cache_mb =
            parse_mb_field(SettingsField::RawCache, "raw_cache_mb", &self.raw_cache_mb, &mut errors);
        let cache_max_mb =
            parse_mb_field(SettingsField::CacheMax, "cache_max_mb", &self.cache_max_mb, &mut errors);
        if !errors.is_empty() {
            return Err(errors);
        }
        let settings = StorageSettings {
            mode: self.mode,
            memory_limit_mb: memory_limit_mb.unwrap_or(0),
            memory_hard_limit_mb: memory_hard_limit_mb.unwrap_or(0),
            page_cache_mb: page_cache_mb.unwrap_or(0),
            raw_cache_mb: raw_cache_mb.unwrap_or(0),
            cache_dir: PathBuf::from(self.cache_dir.trim()),
            forms_cache: self.forms_cache,
            cache_compression: self.cache_compression,
            cache_max_mb: cache_max_mb.unwrap_or(0),
        };
        if let Err(message) = settings.validate() {
            let field = if message.contains("HARD_LIMIT") {
                SettingsField::MemoryHardLimit
            } else if message.contains("CACHE_DIR") {
                SettingsField::CacheDir
            } else {
                SettingsField::General
            };
            let message = match field {
                SettingsField::MemoryHardLimit => format!(
                    "Жёсткий лимит ({}) должен быть не меньше мягкого ({})",
                    settings.memory_hard_limit_mb, settings.memory_limit_mb
                ),
                SettingsField::CacheDir => "Каталог кэша не должен быть пустым".to_string(),
                _ => message,
            };
            errors.push(FieldError { field, message });
            // `validate` returns the first cross-field problem; still report an
            // empty cache directory alongside a hard/soft limit mismatch.
            if field != SettingsField::CacheDir && settings.cache_dir.as_os_str().is_empty() {
                errors.push(FieldError {
                    field: SettingsField::CacheDir,
                    message: "Каталог кэша не должен быть пустым".to_string(),
                });
            }
        }
        if errors.is_empty() {
            Ok(settings)
        } else {
            Err(errors)
        }
    }
}

fn parse_mb_field(
    field: SettingsField,
    name: &str,
    value: &str,
    errors: &mut Vec<FieldError>,
) -> Option<u64> {
    match parse_mb_text(value) {
        Ok(v) => Some(v),
        Err(message) => {
            errors.push(FieldError {
                field,
                message: format!("{}: {}", name, message),
            });
            None
        }
    }
}

/// Parse a non-negative megabyte value (same suffixes as the INI/env parser:
/// `256`, `256m`, `256MB`).
pub(super) fn parse_mb_text(value: &str) -> Result<u64, String> {
    let trimmed = value.trim();
    let lower = trimmed.to_ascii_lowercase();
    let num = if let Some(s) = lower.strip_suffix("mb") {
        s
    } else if let Some(s) = lower.strip_suffix('m') {
        s
    } else {
        lower.as_str()
    }
    .trim();
    if num.is_empty() {
        return Err("укажите целое число МБ (0 = без ограничения/отключено)".to_string());
    }
    num.parse::<u64>()
        .map_err(|_| format!("не число МБ: «{}»", trimmed))
}

/// One-line preview of what «Сохранить» will apply.
pub(super) fn preview_line(fields: &SettingsFields) -> Result<String, Vec<FieldError>> {
    let s = fields.to_settings()?;
    Ok(format!(
        "Будет применено: режим {} (фактический {}), кэш страниц {:.1} МБ, raw-кэш {:.1} МБ, лимит дискового кэша {}",
        s.mode.as_str(),
        s.resolved_mode().as_str(),
        s.effective_page_cache_bytes() as f64 / MIB as f64,
        s.effective_raw_cache_bytes() as f64 / MIB as f64,
        limit_text(s.cache_max_mb, s.effective_cache_max_bytes())
    ))
}

fn format_mb(bytes: u64) -> String {
    format!("{:.1} МБ", bytes as f64 / MIB as f64)
}

fn limit_text(limit_mb: u64, bytes: u64) -> String {
    if limit_mb == 0 {
        "без ограничения (0 МБ)".to_string()
    } else {
        format_mb(bytes)
    }
}

/// Status rows shown in the window (labels and formatted values).
pub(super) fn format_status_lines(
    settings: &StorageSettings,
    status: &MemoryStatus,
    base_path: Option<&Path>,
) -> Vec<(String, String)> {
    let cache_dir = match base_path {
        Some(base) => settings.cache_dir_for(base).display().to_string(),
        None => format!("{} (база не открыта)", settings.cache_dir.display()),
    };
    vec![
        ("Текущий RSS".to_string(), format_mb(status.current_rss_bytes)),
        ("Пик RSS".to_string(), format_mb(status.peak_rss_bytes)),
        (
            "Мягкий лимит".to_string(),
            limit_text(settings.memory_limit_mb, status.soft_limit_bytes),
        ),
        (
            "Жёсткий лимит".to_string(),
            limit_text(settings.memory_hard_limit_mb, status.hard_limit_bytes),
        ),
        (
            "Давление памяти".to_string(),
            pressure_label(status.pressure).to_string(),
        ),
        (
            "Режим (фактический)".to_string(),
            settings.resolved_mode().as_str().to_string(),
        ),
        (
            "Кэш страниц (факт.)".to_string(),
            format_mb(status.page_cache_bytes),
        ),
        (
            "Кэш raw (факт.)".to_string(),
            format_mb(status.raw_cache_bytes),
        ),
        (
            "Лимит дискового кэша".to_string(),
            limit_text(settings.cache_max_mb, settings.effective_cache_max_bytes()),
        ),
        ("Каталог кэша базы".to_string(), cache_dir),
        (
            "Кэш форм на диске".to_string(),
            if settings.forms_cache { "включён" } else { "отключён" }.to_string(),
        ),
        (
            "Сжатие кэша".to_string(),
            if settings.cache_compression { "включено" } else { "отключено" }.to_string(),
        ),
    ]
}

/// Why saving failed: field validation errors (nothing written/applied) or an
/// I/O error from writing the INI file.
#[derive(Debug)]
pub(super) enum SaveError {
    Fields(Vec<FieldError>),
    Io(String),
}

/// Validate the form, atomically save the INI file (to `path_override` or the
/// `REMOVE1C_CONFIG` / `%APPDATA%\remove-1c\storage.ini` path) and apply the
/// settings process-wide. On any error the previous global settings stay in
/// effect.
pub(super) fn save_and_apply(
    fields: &SettingsFields,
    path_override: Option<&Path>,
) -> Result<(StorageSettings, PathBuf), SaveError> {
    let settings = fields.to_settings().map_err(SaveError::Fields)?;
    let path = match path_override {
        Some(path) => path.to_path_buf(),
        None => ini_path().map_err(SaveError::Io)?,
    };
    save_ini_file(&settings, &path).map_err(SaveError::Io)?;
    set_storage_settings(settings.clone());
    Ok((settings, path))
}

/// State of the window.
#[derive(Clone)]
pub(super) struct SettingsWindowState {
    pub open: bool,
    pub fields: SettingsFields,
    pub errors: Vec<FieldError>,
    /// Last action result: `(is_error, message)`.
    pub status: Option<(bool, String)>,
    pub last_rect: egui::Rect,
}

impl Default for SettingsWindowState {
    fn default() -> Self {
        SettingsWindowState {
            open: false,
            fields: SettingsFields::default(),
            errors: Vec::new(),
            status: None,
            last_rect: egui::Rect::NOTHING,
        }
    }
}

impl SettingsWindowState {
    fn reload_from(&mut self, settings: &StorageSettings) {
        self.fields = SettingsFields::from_settings(settings);
        self.errors.clear();
    }

    fn reset_to_defaults(&mut self) {
        self.fields = SettingsFields::default();
        self.errors.clear();
        self.status = Some((
            false,
            "Поля сброшены к значениям по умолчанию — нажмите «Сохранить», чтобы записать и применить"
                .to_string(),
        ));
    }

    fn save(&mut self) {
        match save_and_apply(&self.fields, None) {
            Ok((settings, path)) => {
                self.reload_from(&settings);
                self.status = Some((
                    false,
                    format!("Сохранено и применено: {}", path.display()),
                ));
            }
            Err(SaveError::Fields(errors)) => {
                let summary = errors
                    .first()
                    .map(|e| e.message.clone())
                    .unwrap_or_else(|| "проверьте поля".to_string());
                self.errors = errors;
                self.status = Some((
                    true,
                    format!("Настройки не применены — исправьте ошибки: {}", summary),
                ));
            }
            Err(SaveError::Io(message)) => {
                self.errors.clear();
                self.status = Some((
                    true,
                    format!("Не удалось сохранить настройки: {}", message),
                ));
            }
        }
    }
}

thread_local! {
    static STATE: RefCell<SettingsWindowState> =
        RefCell::new(SettingsWindowState::default());
}

fn take_open_state() -> Option<SettingsWindowState> {
    STATE.with(|slot| {
        let mut guard = slot.borrow_mut();
        if guard.open {
            Some(std::mem::take(&mut *guard))
        } else {
            None
        }
    })
}

fn put_state(state: SettingsWindowState) {
    STATE.with(|slot| {
        *slot.borrow_mut() = state;
    });
}

/// Opens the window, loading the currently applied settings into the form.
pub(super) fn open() {
    let current = storage_settings();
    STATE.with(|slot| {
        let mut state = slot.borrow_mut();
        state.open = true;
        state.reload_from(&current);
        state.status = None;
        state.last_rect = egui::Rect::NOTHING;
    });
}

pub(super) fn close() {
    STATE.with(|slot| {
        let mut state = slot.borrow_mut();
        state.open = false;
        state.last_rect = egui::Rect::NOTHING;
    });
}

pub(super) fn toggle() {
    if is_open() {
        close();
    } else {
        open();
    }
}

pub(super) fn is_open() -> bool {
    STATE.with(|slot| slot.borrow().open)
}

/// True when `pt` lies over the open settings window (used to keep clicks
/// from falling through to the painted configurator/enterprise shells).
pub(super) fn pointer_captured(_ctx: &egui::Context, pt: egui::Pos2) -> bool {
    STATE.with(|slot| {
        let state = slot.borrow();
        state.open && state.last_rect.contains(pt)
    })
}

/// Global shortcut Ctrl+Shift+M (physical M also matches non-Latin layouts).
pub(super) fn shortcut_pressed(ctx: &egui::Context) -> bool {
    ctx.input(|i| {
        i.events.iter().any(|ev| {
            matches!(
                ev,
                egui::Event::Key {
                    key,
                    physical_key,
                    pressed: true,
                    modifiers,
                    ..
                } if (*key == egui::Key::M || *physical_key == Some(egui::Key::M))
                    && (modifiers.ctrl || modifiers.command)
                    && modifiers.shift
            )
        })
    })
}

fn numeric_row(
    ui: &mut egui::Ui,
    label: &str,
    id: &str,
    value: &mut String,
    error: Option<&str>,
    hint: &str,
) {
    ui.label(label);
    ui.vertical(|ui| {
        ui.add(
            egui::TextEdit::singleline(value)
                .id(egui::Id::unique(id))
                .desired_width(150.0)
                .hint_text(hint),
        );
        if let Some(message) = error {
            ui.colored_label(ERROR_COLOR, message);
        }
    });
    ui.end_row();
}

enum WindowAction {
    Save,
    Reset,
    Close,
}

/// Draws the window when open. `base_path` is the current infobase path (if
/// known) used for the effective per-base cache directory.
pub(super) fn draw(ctx: &egui::Context, base_path: Option<&Path>) {
    let Some(mut state) = take_open_state() else {
        return;
    };
    let mut open = state.open;
    let mut action: Option<WindowAction> = None;
    let ini_file = ini_path();
    let applied = storage_settings();
    let status = applied.memory_status();
    let status_lines = format_status_lines(&applied, &status, base_path);
    let preview = preview_line(&state.fields);
    let errors = state.errors.clone();
    let last_status = state.status.clone();
    let error_for = |field: SettingsField| -> Option<String> {
        errors
            .iter()
            .find(|e| e.field == field)
            .map(|e| e.message.clone())
    };

    let response = egui::Window::new(WINDOW_TITLE)
        .id(egui::Id::unique(WINDOW_ID))
        .open(&mut open)
        .collapsible(false)
        .resizable(true)
        .default_size([720.0, 660.0])
        .min_size([560.0, 420.0])
        .show(ctx, |ui| {
            match &ini_file {
                Ok(path) => {
                    ui.label(format!("Файл настроек: {}", path.display()));
                }
                Err(e) => {
                    ui.colored_label(ERROR_COLOR, format!("Файл настроек: {}", e));
                }
            }
            ui.label(
                egui::RichText::new(format!(
                    "Быстрый вызов: {} (или меню «Администрирование» / ☰ в предприятии)",
                    SHORTCUT_HINT
                ))
                .weak(),
            );
            ui.separator();
            egui::ScrollArea::vertical()
                .id_salt("storage_settings_scroll")
                .max_height(500.0)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    egui::Grid::new("storage_settings_form")
                        .num_columns(2)
                        .spacing([14.0, 8.0])
                        .show(ui, |ui| {
                            ui.label("Режим хранилища:");
                            egui::ComboBox::from_id_salt("storage_settings_mode")
                                .selected_text(mode_label(state.fields.mode))
                                .width(220.0)
                                .show_ui(ui, |ui| {
                                    for mode in ALL_MODES {
                                        ui.selectable_value(
                                            &mut state.fields.mode,
                                            mode,
                                            mode_label(mode),
                                        );
                                    }
                                });
                            ui.end_row();

                            numeric_row(
                                ui,
                                "Мягкий лимит памяти, МБ:",
                                "storage_settings_memory_limit",
                                &mut state.fields.memory_limit_mb,
                                error_for(SettingsField::MemoryLimit).as_deref(),
                                "0 = без мягкого лимита",
                            );
                            numeric_row(
                                ui,
                                "Жёсткий лимит памяти, МБ:",
                                "storage_settings_memory_hard_limit",
                                &mut state.fields.memory_hard_limit_mb,
                                error_for(SettingsField::MemoryHardLimit).as_deref(),
                                "0 = без жёсткого лимита",
                            );
                            numeric_row(
                                ui,
                                "Кэш страниц 1CD, МБ:",
                                "storage_settings_page_cache",
                                &mut state.fields.page_cache_mb,
                                error_for(SettingsField::PageCache).as_deref(),
                                "64",
                            );
                            numeric_row(
                                ui,
                                "Кэш raw-таблиц, МБ:",
                                "storage_settings_raw_cache",
                                &mut state.fields.raw_cache_mb,
                                error_for(SettingsField::RawCache).as_deref(),
                                "128",
                            );
                            numeric_row(
                                ui,
                                "Лимит дискового кэша базы, МБ:",
                                "storage_settings_cache_max",
                                &mut state.fields.cache_max_mb,
                                error_for(SettingsField::CacheMax).as_deref(),
                                "512; 0 = без ограничения",
                            );

                            ui.label("Каталог кэша:");
                            ui.vertical(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut state.fields.cache_dir)
                                        .id(egui::Id::unique("storage_settings_cache_dir"))
                                        .desired_width(430.0)
                                        .hint_text("каталог для кэша по базам"),
                                );
                                if let Some(message) = error_for(SettingsField::CacheDir) {
                                    ui.colored_label(ERROR_COLOR, message);
                                }
                            });
                            ui.end_row();
                        });
                    ui.checkbox(
                        &mut state.fields.forms_cache,
                        "Разрешить дисковый кэш форм (forms_cache)",
                    );
                    ui.checkbox(
                        &mut state.fields.cache_compression,
                        "Сжимать записи дискового кэша (cache_compression)",
                    );
                    if let Some(message) = error_for(SettingsField::General) {
                        ui.colored_label(ERROR_COLOR, message);
                    }
                    ui.add_space(4.0);
                    match &preview {
                        Ok(line) => {
                            ui.colored_label(OK_COLOR, line);
                        }
                        Err(_) => {
                            ui.label(
                                egui::RichText::new(
                                    "Проверьте поля: нажмите «Сохранить» для подробных ошибок",
                                )
                                .weak(),
                            );
                        }
                    }
                    ui.separator();
                    ui.label(egui::RichText::new("Текущее состояние (применённые настройки)").strong());
                    egui::Grid::new("storage_settings_status")
                        .num_columns(2)
                        .spacing([14.0, 4.0])
                        .striped(true)
                        .show(ui, |ui| {
                            for (label, value) in &status_lines {
                                ui.label(label);
                                ui.label(value);
                                ui.end_row();
                            }
                        });
                });
            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("Сохранить").clicked() {
                    action = Some(WindowAction::Save);
                }
                if ui.button("Сбросить").clicked() {
                    action = Some(WindowAction::Reset);
                }
                if ui.button("Закрыть").clicked() {
                    action = Some(WindowAction::Close);
                }
            });
            if let Some((is_error, message)) = &last_status {
                ui.colored_label(
                    if *is_error { ERROR_COLOR } else { OK_COLOR },
                    message,
                );
            }
        });

    match action {
        Some(WindowAction::Save) => state.save(),
        Some(WindowAction::Reset) => state.reset_to_defaults(),
        Some(WindowAction::Close) => {
            open = false;
            state.open = false;
        }
        None => {}
    }
    state.open = open;
    if let Some(iris) = response {
        if state.open {
            state.last_rect = iris.response.rect;
        } else {
            state.last_rect = egui::Rect::NOTHING;
        }
    } else if !state.open {
        state.last_rect = egui::Rect::NOTHING;
    }
    put_state(state);
}

#[cfg(test)]
mod tests {
    use super::*;
    use remove_1c::core::storage::MemoryPressure;

    fn run_ctx(ctx: &egui::Context, input: egui::RawInput, f: impl FnMut(&egui::Context)) {
        let mut out = ctx.run_pass(input, f);
        out.textures_delta.clear();
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "remove1c-settings-window-test-{}-{}-{}",
            tag,
            std::process::id(),
            nanos
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn fields_round_trip_settings() {
        let settings = StorageSettings {
            mode: StorageMode::Hybrid,
            memory_limit_mb: 300,
            memory_hard_limit_mb: 600,
            page_cache_mb: 32,
            raw_cache_mb: 64,
            cache_dir: PathBuf::from(r"C:\temp\remove1c-cache"),
            forms_cache: false,
            cache_compression: true,
            cache_max_mb: 256,
        };
        let fields = SettingsFields::from_settings(&settings);
        assert_eq!(fields.mode, StorageMode::Hybrid);
        assert_eq!(fields.memory_limit_mb, "300");
        assert_eq!(fields.cache_dir, r"C:\temp\remove1c-cache");
        assert!(!fields.forms_cache);
        assert!(fields.cache_compression);
        assert_eq!(fields.to_settings().unwrap(), settings);
    }

    #[test]
    fn mb_text_accepts_suffixes_and_rejects_garbage() {
        assert_eq!(parse_mb_text("64").unwrap(), 64);
        assert_eq!(parse_mb_text(" 16MB ").unwrap(), 16);
        assert_eq!(parse_mb_text("8m").unwrap(), 8);
        assert_eq!(parse_mb_text("0").unwrap(), 0);
        assert!(parse_mb_text("").is_err());
        assert!(parse_mb_text("-5").is_err());
        assert!(parse_mb_text("abc").is_err());
        assert!(parse_mb_text("1.5").is_err());
    }

    #[test]
    fn invalid_fields_report_inline_errors_and_do_not_build_settings() {
        let mut fields = SettingsFields::default();
        fields.memory_limit_mb = "200".into();
        fields.memory_hard_limit_mb = "100".into();
        fields.page_cache_mb = "oops".into();
        fields.raw_cache_mb = " ".into();
        fields.cache_max_mb = "-1".into();
        fields.cache_dir = "   ".into();
        let errors = fields.to_settings().unwrap_err();
        let has = |field| errors.iter().any(|e| e.field == field);
        assert!(has(SettingsField::PageCache), "{:?}", errors);
        assert!(has(SettingsField::RawCache), "{:?}", errors);
        assert!(has(SettingsField::CacheMax), "{:?}", errors);

        // Only cross-field / empty-dir validation once numbers parse.
        let mut fields = SettingsFields::default();
        fields.memory_limit_mb = "200".into();
        fields.memory_hard_limit_mb = "100".into();
        fields.cache_dir = "   ".into();
        let errors = fields.to_settings().unwrap_err();
        assert!(errors.iter().any(|e| e.field == SettingsField::MemoryHardLimit));
        assert!(errors.iter().any(|e| e.field == SettingsField::CacheDir));
        assert!(errors.iter().all(|e| !e.message.is_empty()));
    }

    #[test]
    fn reset_button_fields_return_to_defaults_without_saving() {
        let mut state = SettingsWindowState::default();
        state.fields.mode = StorageMode::Disk;
        state.fields.page_cache_mb = "999".into();
        state.fields.cache_dir = r"D:\custom".into();
        state.fields.forms_cache = false;
        state.errors.push(FieldError {
            field: SettingsField::PageCache,
            message: "bad".into(),
        });
        state.reset_to_defaults();
        assert_eq!(state.fields, SettingsFields::from_settings(&StorageSettings::default()));
        assert!(state.errors.is_empty());
        let (is_error, message) = state.status.clone().unwrap();
        assert!(!is_error);
        assert!(message.contains("по умолчанию"));
    }

    #[test]
    fn status_lines_show_memory_pressure_and_effective_values() {
        let settings = StorageSettings {
            mode: StorageMode::Hybrid,
            memory_limit_mb: 100,
            memory_hard_limit_mb: 200,
            page_cache_mb: 32,
            raw_cache_mb: 48,
            cache_dir: PathBuf::from(r"C:\cache-root"),
            forms_cache: false,
            cache_compression: true,
            cache_max_mb: 512,
        };
        let status = settings.memory_status_for(150 * MIB, 220 * MIB);
        assert_eq!(status.pressure, MemoryPressure::SoftLimit);
        let base = Path::new(r"C:\bases\demo.1CD");
        let lines = format_status_lines(&settings, &status, Some(base));
        let joined = lines
            .iter()
            .map(|(k, v)| format!("{}={}", k, v))
            .collect::<Vec<_>>()
            .join(" | ");
        assert!(joined.contains("150.0 МБ"), "{}", joined);
        assert!(joined.contains("220.0 МБ"), "{}", joined);
        assert!(joined.contains("SoftLimit"), "{}", joined);
        assert!(joined.contains("hybrid"), "{}", joined);
        assert!(joined.contains("32.0 МБ"), "{}", joined);
        assert!(joined.contains("48.0 МБ"), "{}", joined);
        assert!(joined.contains("512.0 МБ"), "{}", joined);
        assert!(
            joined.contains(&settings.cache_dir_for(base).display().to_string()),
            "{}",
            joined
        );
        assert!(joined.contains("отключён"), "{}", joined);

        let no_base = format_status_lines(&settings, &status, None);
        assert!(
            no_base
                .iter()
                .any(|(k, v)| k == "Каталог кэша базы" && v.contains("база не открыта"))
        );
    }

    #[test]
    fn preview_line_reports_effective_mode_and_caches() {
        let mut fields = SettingsFields::default();
        fields.mode = StorageMode::Auto;
        fields.memory_limit_mb = "256".into();
        let line = preview_line(&fields).unwrap();
        assert!(line.contains("auto") && line.contains("hybrid"), "{}", line);
        assert!(line.contains("64.0 МБ"), "{}", line);
        assert!(line.contains("128.0 МБ"), "{}", line);
        assert!(line.contains("512.0 МБ"), "{}", line);

        fields.page_cache_mb = "x".into();
        assert!(preview_line(&fields).is_err());
    }

    #[test]
    fn open_toggle_close_and_draw_pointer_capture() {
        close();
        assert!(!is_open());
        open();
        assert!(is_open());
        toggle();
        assert!(!is_open());
        toggle();
        assert!(is_open());

        let ctx = egui::Context::default();
        let mut input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(1200.0, 800.0),
            )),
            ..Default::default()
        };
        let _ = run_ctx(&ctx, input.clone(), |ctx| draw(ctx, None));
        input.time = Some(1.0);
        let _ = run_ctx(&ctx, input, |ctx| draw(ctx, None));
        let rect = STATE.with(|slot| slot.borrow().last_rect);
        assert!(rect.width() > 0.0 && rect.height() > 0.0, "{:?}", rect);
        assert!(pointer_captured(&ctx, rect.center()));
        assert!(!pointer_captured(&ctx, egui::pos2(1.0, 1.0)));
        close();
        assert!(!is_open());
        assert!(!pointer_captured(&ctx, rect.center()));
    }

    #[test]
    fn save_and_apply_writes_ini_and_applies_global_settings() {
        let dir = temp_dir("save");
        let path = dir.join("storage.ini");
        let previous = storage_settings();
        let settings = StorageSettings {
            mode: StorageMode::Disk,
            memory_limit_mb: 0,
            memory_hard_limit_mb: 0,
            page_cache_mb: 15,
            raw_cache_mb: 30,
            cache_dir: dir.join("cache"),
            forms_cache: false,
            cache_compression: false,
            cache_max_mb: 120,
        };
        let fields = SettingsFields::from_settings(&settings);
        let (applied, saved_to) = save_and_apply(&fields, Some(&path)).unwrap();
        assert_eq!(saved_to, path);
        assert_eq!(applied, settings);
        assert_eq!(storage_settings(), settings);
        assert_eq!(StorageSettings::from_ini_file(&path).unwrap(), settings);

        // Invalid fields never write and leave the applied settings untouched.
        let mut bad = fields.clone();
        bad.page_cache_mb = "nope".into();
        let err = save_and_apply(&bad, Some(&dir.join("bad.ini"))).unwrap_err();
        match err {
            SaveError::Fields(errors) => {
                assert!(errors.iter().any(|e| e.field == SettingsField::PageCache))
            }
            other => panic!("unexpected error: {:?}", other),
        }
        assert!(!dir.join("bad.ini").exists());
        assert_eq!(storage_settings(), settings);

        set_storage_settings(previous);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shortcut_detection_matches_ctrl_shift_m() {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::M,
                physical_key: Some(egui::Key::M),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers {
                    ctrl: true,
                    shift: true,
                    ..Default::default()
                },
            }],
            ..Default::default()
        };
        run_ctx(&ctx, input, |ctx| {
            assert!(shortcut_pressed(ctx));
        });
        let input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::M,
                physical_key: Some(egui::Key::M),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::default(),
            }],
            ..Default::default()
        };
        run_ctx(&ctx, input, |ctx| {
            assert!(!shortcut_pressed(ctx));
        });
    }
}
