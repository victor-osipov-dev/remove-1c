//! Startup window for selecting an infobase: list, launch buttons and the
//! add/edit/delete/settings dialogs. Painted with the same immediate-mode kit
//! as the rest of the GUI.

use remove_1c::startup::{self, InfoBase, InfoBaseList};
use remove_1c::ui::kit::text;
use eframe::egui;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const WIN_W: f32 = 518.0;
pub const WIN_H: f32 = 458.0;

const TITLE_H: f32 = 32.0;
const LIST_X: f32 = 19.0;
const LIST_Y: f32 = 78.0;
const LIST_W: f32 = 330.0;
const LIST_H: f32 = 288.0;
const ROW_H: f32 = 29.0;
const BTN_X: f32 = 361.0;
const BTN_W: f32 = 149.0;
const BTN_H: f32 = 28.0;

const BODY: egui::Color32 = egui::Color32::from_rgb(0xFA, 0xFA, 0xFA);
const BORDER: egui::Color32 = egui::Color32::from_rgb(0x9C, 0x9C, 0x9C);
const BTN_TOP: egui::Color32 = egui::Color32::from_rgb(0xFD, 0xFD, 0xFD);
const BTN_BOT: egui::Color32 = egui::Color32::from_rgb(0xE7, 0xE7, 0xE7);
const BTN_BORDER: egui::Color32 = egui::Color32::from_rgb(0xA8, 0xA8, 0xA8);
const BTN_HOVER_TOP: egui::Color32 = egui::Color32::from_rgb(0xF2, 0xF8, 0xFF);
const BTN_HOVER_BOT: egui::Color32 = egui::Color32::from_rgb(0xD9, 0xE9, 0xFB);
const LINK_COLOR: egui::Color32 = egui::Color32::from_rgb(0x1A, 0x1A, 0x1A);
const CAPTION_GREEN: egui::Color32 = egui::Color32::from_rgb(0x2A, 0x9B, 0x72);
const SEL_TOP: egui::Color32 = egui::Color32::from_rgb(0xFF, 0xEE, 0x96);
const SEL_BOT: egui::Color32 = egui::Color32::from_rgb(0xFF, 0xD6, 0x52);
const SEL_BORDER: egui::Color32 = egui::Color32::from_rgb(0xF0, 0xB0, 0x22);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchMode {
    Enterprise,
    Designer,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchRequest {
    pub mode: LaunchMode,
    pub base: InfoBase,
}

pub struct LauncherOutput {
    pub launch: Option<LaunchRequest>,
    pub exit: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Dialog {
    Add {
        name: String,
        path: String,
        error: String,
        focus: u8,
    },
    Edit {
        index: usize,
        name: String,
        path: String,
        error: String,
        focus: u8,
    },
    Settings {
        store: String,
        work_root: String,
        error: String,
        focus: u8,
    },
    Link {
        link: String,
        error: String,
    },
    Message {
        title: String,
        text: String,
    },
}

/// Extract a base path from a 1C-style link like `File="C:\Base";`, an
/// `e1c://`-less path or a plain quoted path. A plain path is returned as-is
/// (trimmed) when it is not empty.
pub fn parse_link_input(text: &str) -> Option<String> {
    let t = text.trim().trim_matches('"').trim();
    if t.is_empty() {
        return None;
    }
    // `File="...";` or `File=...;` (case-insensitive key)
    if t.len() >= 5 && t[..5].eq_ignore_ascii_case("file=") {
        let rest = t[5..].trim().trim_end_matches(';').trim();
        let rest = rest.trim_matches('"').trim();
        return (!rest.is_empty()).then(|| rest.to_string());
    }
    if let Some(pos) = t.to_ascii_lowercase().find("file=\"") {
        let after = &t[pos + 6..];
        if let Some(end) = after.find('"') {
            let p = after[..end].trim();
            return (!p.is_empty()).then(|| p.to_string());
        }
    }
    let t = t.trim_end_matches(';').trim().trim_matches('"').trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// Row index under the pointer inside the list box.
fn row_at_y(top: f32, scroll: f32, y: f32) -> Option<usize> {
    if y < top {
        return None;
    }
    let idx = ((y - top + scroll) / ROW_H).floor();
    (idx >= 0.0).then_some(idx as usize)
}

fn appdata_dir() -> Option<PathBuf> {
    std::env::var_os("REMOVE1C_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
}

fn settings_file() -> Option<PathBuf> {
    appdata_dir().map(|d| d.join("remove-1c").join("settings.txt"))
}

fn load_settings() -> (Option<PathBuf>, String) {
    let mut store = None;
    let mut work_root = String::new();
    if let Some(path) = settings_file() {
        if let Ok(text) = std::fs::read_to_string(&path) {
            for line in text.lines() {
                if let Some(v) = line.strip_prefix("store=") {
                    let v = v.trim();
                    if !v.is_empty() {
                        store = Some(PathBuf::from(v));
                    }
                } else if let Some(v) = line.strip_prefix("work_root=") {
                    work_root = v.trim().to_string();
                }
            }
        }
    }
    (store, work_root)
}

fn save_settings(store: &Path, work_root: &str) -> Result<(), String> {
    let Some(path) = settings_file() else {
        return Ok(());
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let text = format!(
        "store={}\nwork_root={}\n",
        store.to_string_lossy(),
        work_root.trim()
    );
    std::fs::write(&path, text).map_err(|e| format!("{}: {}", path.display(), e))
}

/// Spawn this executable as the enterprise or configurator client for `base`.
pub fn spawn_child(
    mode: LaunchMode,
    base: &Path,
    extra_env: &[(&str, &str)],
) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = std::process::Command::new(exe);
    cmd.env("REMOVE1C_NO_LAUNCHER", "1");
    cmd.env("REMOVE1C_BASE", base);
    cmd.env(
        "REMOVE1C_MODE",
        match mode {
            LaunchMode::Designer => "designer",
            LaunchMode::Enterprise => "enterprise",
        },
    );
    // Do not leak the parent's startup overrides into the child: it must load
    // exactly the base/project selected here (extra_env may add its own).
    for key in [
        "REMOVE1C_PROJECT",
        "REMOVE1C_SEED",
        "REMOVE1C_SAVE_TO",
        "REMOVE1C_GUI_OPEN",
        "REMOVE1C_GUI_ITEM",
        "REMOVE1C_DT",
        "REMOVE1C_FORM_EXTENSIONS",
    ] {
        cmd.env_remove(key);
    }
    for (k, v) in extra_env {
        if v.is_empty() {
            cmd.env_remove(k);
        } else {
            cmd.env(k, v);
        }
    }
    cmd.spawn().map(|_| ()).map_err(|e| e.to_string())
}

pub struct Launcher {
    list: InfoBaseList,
    view: Vec<InfoBase>,
    selected: usize,
    dialog: Option<Dialog>,
    store_path: Option<PathBuf>,
    work_root: String,
    scroll: f32,
    last_click: Option<(usize, Instant)>,
    pending_link_launch: Option<PathBuf>,
}

impl Default for Launcher {
    fn default() -> Self {
        Launcher::new()
    }
}

impl Launcher {
    pub fn new() -> Launcher {
        let (custom_store, work_root) = load_settings();
        let store_path = custom_store
            .or_else(startup::default_store_path)
            .or_else(|| appdata_dir().map(|d| d.join("remove-1c").join("ibases.v8i")));
        let list = match &store_path {
            Some(p) if p.exists() => InfoBaseList::load(p),
            _ => InfoBaseList::load_or_import(),
        };
        if let Some(p) = &store_path {
            if !p.exists() {
                let _ = list.save(p);
            }
        }
        let mut launcher = Launcher {
            list,
            view: Vec::new(),
            selected: 0,
            dialog: None,
            store_path,
            work_root,
            scroll: 0.0,
            last_click: None,
            pending_link_launch: None,
        };
        launcher.rebuild_view(None);
        launcher
    }

    pub fn show_message(&mut self, title: &str, text: &str) {
        self.dialog = Some(Dialog::Message {
            title: title.to_string(),
            text: text.to_string(),
        });
    }

    pub fn work_root_for_spawn(&self) -> Option<PathBuf> {
        let trimmed = self.work_root.trim();
        (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
    }

    fn persist_list(&self) -> Result<(), String> {
        match &self.store_path {
            Some(p) => self.list.save(p).map_err(|e| format!("{}: {}", p.display(), e)),
            None => Ok(()),
        }
    }

    fn rebuild_view(&mut self, keep: Option<&str>) {
        self.view = self.list.sorted();
        if let Some(name) = keep {
            if let Some(pos) = self.view.iter().position(|b| b.name == name) {
                self.selected = pos;
                return;
            }
        }
        if self.selected >= self.view.len() {
            self.selected = self.view.len().saturating_sub(1);
        }
    }

    fn selected_base(&self) -> Option<&InfoBase> {
        self.view.get(self.selected)
    }

    fn select(&mut self, idx: usize) {
        if idx < self.view.len() && idx != self.selected {
            self.selected = idx;
            self.scroll = self.scroll.min((self.view.len() as f32 * ROW_H - LIST_H).max(0.0));
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) -> LauncherOutput {
        let rect = ui.max_rect();
        let x = rect.left();
        let y = rect.top();
        let ctx = ui.ctx().clone();
        let p = ui.painter().clone();
        let events = ctx.input(|i| i.events.clone());
        let pointer = ctx.input(|i| i.pointer.latest_pos());
        let clicked = ctx.input(|i| i.pointer.primary_clicked());
        let dbl_clicked = ctx.input(|i| i.pointer.button_double_clicked(egui::PointerButton::Primary));

        p.rect_filled(rect, 0.0, BODY);
        p.rect_stroke(
            rect,
            0.0,
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0x8C, 0x8C, 0x8C)),
            egui::StrokeKind::Inside,
        );

        // ---- title bar ----------------------------------------------------
        let title_rect = egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(rect.width(), TITLE_H));
        p.rect_filled(title_rect, 0.0, egui::Color32::WHITE);
        p.line_segment(
            [
                egui::pos2(x, y + TITLE_H),
                egui::pos2(x + rect.width(), y + TITLE_H),
            ],
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0xE3, 0xE3, 0xE3)),
        );
        text(
            &p,
            x + 16.0,
            y + 7.0,
            "remove-1c — выбор информационной базы",
            17.0,
            egui::Color32::from_rgb(0x1F, 0x1F, 0x1F),
        );
        let close_rect = egui::Rect::from_min_size(
            egui::pos2(x + rect.width() - 40.0, y),
            egui::vec2(40.0, TITLE_H),
        );
        let close_hover = pointer.map(|pt| close_rect.contains(pt)).unwrap_or(false);
        if close_hover {
            p.rect_filled(close_rect, 0.0, egui::Color32::from_rgb(0xE8, 0x11, 0x23));
        }
        p.text(
            close_rect.center(),
            egui::Align2::CENTER_CENTER,
            "✕",
            egui::FontId::proportional(14.0),
            if close_hover {
                egui::Color32::WHITE
            } else {
                egui::Color32::from_rgb(0x30, 0x30, 0x30)
            },
        );

        // Title-bar press-drag and resize handles (a drag cancels egui's click
        // event, so this must run on press; the list stays clickable).
        let pressed = ctx.input(|i| i.pointer.primary_pressed());
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        if pressed {
            if let Some(pt) = pointer {
                use egui::{ResizeDirection as RD, ViewportCommand as VC};
                let (x0, y0, r0, b0) = (x, y, x + rect.width(), y + rect.height());
                let e = 5.0;
                let (dl, dr, dt, db) = (pt.x - x0, r0 - pt.x, pt.y - y0, b0 - pt.y);
                if !maximized {
                    let dir = if dl >= 0.0 && dt >= 0.0 && dl <= e && dt <= e {
                        Some(RD::NorthWest)
                    } else if dr >= 0.0 && dt >= 0.0 && dr <= e && dt <= e {
                        Some(RD::NorthEast)
                    } else if dl >= 0.0 && db >= 0.0 && dl <= e && db <= e {
                        Some(RD::SouthWest)
                    } else if dr >= 0.0 && db >= 0.0 && dr <= e && db <= e {
                        Some(RD::SouthEast)
                    } else if dl >= 0.0 && dl <= e {
                        Some(RD::West)
                    } else if dr >= 0.0 && dr <= e {
                        Some(RD::East)
                    } else if dt >= 0.0 && dt <= e {
                        Some(RD::North)
                    } else if db >= 0.0 && db <= e {
                        Some(RD::South)
                    } else {
                        None
                    };
                    if let Some(d) = dir {
                        ctx.send_viewport_cmd(VC::BeginResize(d));
                    }
                }
                if title_rect.contains(pt) && !close_rect.contains(pt) && self.dialog.is_none() && dl > e && dr > e && dt > e {
                    if ctx.input(|i| i.pointer.button_double_clicked(egui::PointerButton::Primary)) {
                        ctx.send_viewport_cmd(VC::Maximized(!maximized));
                    } else {
                        ctx.send_viewport_cmd(VC::StartDrag);
                    }
                }
            }
        }

        if clicked {
            if let Some(pt) = pointer {
                if close_rect.contains(pt) && self.dialog.is_none() {
                    return LauncherOutput {
                        launch: None,
                        exit: true,
                    };
                }
            }
        }

        // ---- static chrome -------------------------------------------------
        text(
            &p,
            x + LIST_X,
            y + 54.0,
            "Информационные базы",
            15.0,
            CAPTION_GREEN,
        );

        let list_rect = egui::Rect::from_min_size(
            egui::pos2(x + LIST_X, y + LIST_Y),
            egui::vec2(LIST_W, LIST_H),
        );
        p.rect_filled(list_rect, 0.0, egui::Color32::WHITE);
        p.rect_stroke(
            list_rect,
            0.0,
            egui::Stroke::new(1.0, BORDER),
            egui::StrokeKind::Inside,
        );

        let has_sel = !self.view.is_empty();
        let has_dialog = self.dialog.is_some();

        // scroll wheel over the list (disabled while a dialog is open)
        if !has_dialog {
            if let Some(pt) = pointer {
                if list_rect.contains(pt) {
                    let dy = ctx.input(|i| i.smooth_scroll_delta.y);
                    if dy != 0.0 {
                        let max_scroll = (self.view.len() as f32 * ROW_H - LIST_H).max(0.0);
                        self.scroll = (self.scroll - dy).clamp(0.0, max_scroll);
                    }
                }
            }
        }

        // rows (clipped)
        let lp = p.with_clip_rect(list_rect.shrink(1.0));
        for (i, base) in self.view.iter().enumerate() {
            let row_top = list_rect.top() + 1.0 + i as f32 * ROW_H - self.scroll;
            let row = egui::Rect::from_min_size(
                egui::pos2(list_rect.left() + 1.0, row_top),
                egui::vec2(list_rect.width() - 2.0, ROW_H - 1.0),
            );
            if row.bottom() < list_rect.top() || row.top() > list_rect.bottom() {
                continue;
            }
            if i == self.selected {
                paint_selection(&lp, row);
            } else if let Some(pt) = pointer {
                if !has_dialog && row.contains(pt) {
                    lp.rect_filled(row, 0.0, egui::Color32::from_rgb(0xEE, 0xF6, 0xFF));
                }
            }
            lp.text(
                egui::pos2(row.left() + 8.0, row.center().y),
                egui::Align2::LEFT_CENTER,
                &base.name,
                egui::FontId::proportional(15.0),
                egui::Color32::from_rgb(0x11, 0x11, 0x11),
            );
        }
        if self.view.is_empty() {
            lp.text(
                list_rect.center(),
                egui::Align2::CENTER_CENTER,
                "Список пуст. Нажмите «Добавить...»",
                egui::FontId::proportional(14.0),
                egui::Color32::from_rgb(0x80, 0x80, 0x80),
            );
        }
        // thin scrollbar when the list overflows
        let content_h = self.view.len() as f32 * ROW_H;
        if content_h > LIST_H {
            let track = egui::Rect::from_min_size(
                egui::pos2(list_rect.right() - 7.0, list_rect.top() + 1.0),
                egui::vec2(6.0, LIST_H - 2.0),
            );
            let thumb_h = (LIST_H / content_h * LIST_H).max(20.0);
            let max_scroll = content_h - LIST_H;
            let t = if max_scroll > 0.0 {
                (self.scroll / max_scroll).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let thumb = egui::Rect::from_min_size(
                egui::pos2(track.left(), track.top() + t * (LIST_H - thumb_h)),
                egui::vec2(track.width(), thumb_h),
            );
            p.rect_filled(thumb, 2.0, egui::Color32::from_rgb(0xC2, 0xC2, 0xC2));
        }

        // right-hand launch buttons with icons
        let ent_rect = egui::Rect::from_min_size(
            egui::pos2(x + BTN_X, y + 80.0),
            egui::vec2(BTN_W, BTN_H),
        );
        let cfg_rect = egui::Rect::from_min_size(
            egui::pos2(x + BTN_X, y + 114.0),
            egui::vec2(BTN_W, BTN_H),
        );
        draw_launch_button(
            &p,
            &ctx,
            ent_rect,
            "Предприятие",
            has_sel && !has_dialog,
            pointer,
            IconKind::Enterprise,
        );
        draw_launch_button(
            &p,
            &ctx,
            cfg_rect,
            "Конфигуратор",
            has_sel && !has_dialog,
            pointer,
            IconKind::Configurator,
        );

        let btn = |dy: f32| {
            egui::Rect::from_min_size(egui::pos2(x + BTN_X, y + dy), egui::vec2(BTN_W, BTN_H))
        };
        let add_rect = btn(202.0);
        let edit_rect = btn(236.0);
        let del_rect = btn(270.0);
        let set_rect = btn(310.0);
        let exit_rect = btn(408.0);
        let link_rect = egui::Rect::from_min_size(
            egui::pos2(x + BTN_X, y + 364.0),
            egui::vec2(BTN_W, 24.0),
        );

        for (r, label, enabled) in [
            (add_rect, "Добавить...", !has_dialog),
            (edit_rect, "Изменить...", has_sel && !has_dialog),
            (del_rect, "Удалить", has_sel && !has_dialog),
            (set_rect, "Настройка...", !has_dialog),
            (exit_rect, "Выход", true),
        ] {
            draw_button(&p, r, label, enabled, pointer);
        }
        // «Перейти по ссылке»: underlined text link, not a bordered button
        let link_hover = !has_dialog
            && pointer.map(|pt| link_rect.contains(pt)).unwrap_or(false);
        let link_col = if link_hover {
            egui::Color32::from_rgb(0x1B, 0x5F, 0xB5)
        } else {
            LINK_COLOR
        };
        p.text(
            egui::pos2(link_rect.center().x, link_rect.top() + 11.0),
            egui::Align2::CENTER_CENTER,
            "Перейти по ссылке",
            egui::FontId::proportional(15.0),
            link_col,
        );
        let link_w = 133.0;
        p.line_segment(
            [
                egui::pos2(link_rect.center().x - link_w / 2.0, link_rect.top() + 20.0),
                egui::pos2(link_rect.center().x + link_w / 2.0, link_rect.top() + 20.0),
            ],
            egui::Stroke::new(1.0, link_col),
        );

        // selected base connection string (bottom-left)
        let path_text = self
            .selected_base()
            .map(|b| b.connect_display())
            .unwrap_or_default();
        let max_chars = 62usize;
        let shown = if path_text.chars().count() > max_chars {
            let mut s: String = path_text.chars().take(max_chars.saturating_sub(1)).collect();
            s.push('…');
            s
        } else {
            path_text
        };
        text(&p, x + LIST_X, y + 382.0, &shown, 14.0, egui::Color32::from_rgb(0x1A, 0x1A, 0x1A));

        // «Низкая скорость соединения» checkbox
        let cb_rect = egui::Rect::from_min_size(egui::pos2(x + LIST_X, y + 416.0), egui::vec2(14.0, 14.0));
        let cb_hit = egui::Rect::from_min_size(egui::pos2(x + LIST_X - 2.0, y + 411.0), egui::vec2(215.0, 24.0));
        let low_speed = self.selected_base().map(|b| b.low_speed).unwrap_or(false);
        let cb_enabled = has_sel && !has_dialog;
        p.rect_filled(cb_rect, 0.0, egui::Color32::WHITE);
        p.rect_stroke(
            cb_rect,
            0.0,
            egui::Stroke::new(
                1.0,
                if cb_enabled {
                    egui::Color32::from_rgb(0x6E, 0x6E, 0x6E)
                } else {
                    egui::Color32::from_rgb(0xB6, 0xB6, 0xB6)
                },
            ),
            egui::StrokeKind::Inside,
        );
        if low_speed {
            let c = egui::Color32::from_rgb(0x1B, 0x5F, 0xB5);
            p.line_segment(
                [egui::pos2(cb_rect.left() + 2.5, cb_rect.top() + 7.0), egui::pos2(cb_rect.left() + 5.5, cb_rect.top() + 10.5)],
                egui::Stroke::new(1.8, c),
            );
            p.line_segment(
                [egui::pos2(cb_rect.left() + 5.5, cb_rect.top() + 10.5), egui::pos2(cb_rect.left() + 11.5, cb_rect.top() + 3.5)],
                egui::Stroke::new(1.8, c),
            );
        }
        text(
            &p,
            x + LIST_X + 21.0,
            y + 415.0,
            "Низкая скорость соединения",
            14.0,
            if cb_enabled {
                egui::Color32::from_rgb(0x4D, 0x4D, 0x4D)
            } else {
                egui::Color32::from_rgb(0x9A, 0x9A, 0x9A)
            },
        );

        // ---- dialog overlay -------------------------------------------------
        if self.dialog.is_some() {
            p.rect_filled(rect, 0.0, egui::Color32::from_rgba_unmultiplied(0, 0, 0, 70));
            self.draw_dialog(&p, &ctx, x, y, &events, pointer, clicked);
            return LauncherOutput {
                launch: None,
                exit: false,
            };
        }

        // ---- non-dialog interactions ---------------------------------------
        if clicked {
            if let Some(pt) = pointer {
                let launch_enterprise = || LaunchRequest {
                    mode: LaunchMode::Enterprise,
                    base: self.view[self.selected].clone(),
                };
                if ent_rect.contains(pt) && has_sel {
                    return LauncherOutput {
                        launch: Some(launch_enterprise()),
                        exit: false,
                    };
                }
                if cfg_rect.contains(pt) && has_sel {
                    return LauncherOutput {
                        launch: Some(LaunchRequest {
                            mode: LaunchMode::Designer,
                            base: self.view[self.selected].clone(),
                        }),
                        exit: false,
                    };
                }
                if add_rect.contains(pt) {
                    self.dialog = Some(Dialog::Add {
                        name: String::new(),
                        path: String::new(),
                        error: String::new(),
                        focus: 0,
                    });
                } else if edit_rect.contains(pt) && has_sel {
                    self.begin_edit();
                } else if del_rect.contains(pt) && has_sel {
                    self.delete_selected();
                } else if set_rect.contains(pt) {
                    let store = self
                        .store_path
                        .as_ref()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    self.dialog = Some(Dialog::Settings {
                        store,
                        work_root: self.work_root.clone(),
                        error: String::new(),
                        focus: 0,
                    });
                } else if link_rect.contains(pt) {
                    self.dialog = Some(Dialog::Link {
                        link: String::new(),
                        error: String::new(),
                    });
                } else if cb_hit.contains(pt) && has_sel {
                    let name = self.view[self.selected].name.clone();
                    if let Some(idx) = self.list.find_index(&name) {
                        self.list.bases[idx].low_speed = !self.list.bases[idx].low_speed;
                        let _ = self.persist_list();
                        self.rebuild_view(Some(&name));
                    }
                } else if exit_rect.contains(pt) {
                    return LauncherOutput {
                        launch: None,
                        exit: true,
                    };
                } else if list_rect.contains(pt) {
                    let rel_y = pt.y - (list_rect.top() + 1.0);
                    if let Some(row) = row_at_y(0.0, self.scroll, rel_y) {
                        if row < self.view.len() {
                            let now_i = Instant::now();
                            let is_dbl = self
                                .last_click
                                .map(|(r, t)| r == row && now_i.duration_since(t) < Duration::from_millis(450))
                                .unwrap_or(false)
                                || (dbl_clicked && row == self.selected);
                            if is_dbl && has_sel {
                                self.last_click = None;
                                return LauncherOutput {
                                    launch: Some(LaunchRequest {
                                        mode: LaunchMode::Enterprise,
                                        base: self.view[row].clone(),
                                    }),
                                    exit: false,
                                };
                            }
                            self.select(row);
                            self.last_click = Some((row, now_i));
                        }
                    }
                }
            }
        }

        // keyboard: arrows / Home / End / Enter
        for ev in &events {
            if let egui::Event::Key {
                key, pressed: true, ..
            } = ev
            {
                match key {
                    egui::Key::ArrowDown => {
                        if self.selected + 1 < self.view.len() {
                            self.select(self.selected + 1);
                            self.ensure_visible();
                        }
                    }
                    egui::Key::ArrowUp => {
                        if self.selected > 0 {
                            self.select(self.selected - 1);
                            self.ensure_visible();
                        }
                    }
                    egui::Key::Home => {
                        self.select(0);
                        self.scroll = 0.0;
                    }
                    egui::Key::End => {
                        if !self.view.is_empty() {
                            self.select(self.view.len() - 1);
                            self.ensure_visible();
                        }
                    }
                    egui::Key::Enter => {
                        if let Some(base) = self.selected_base() {
                            return LauncherOutput {
                                launch: Some(LaunchRequest {
                                    mode: LaunchMode::Enterprise,
                                    base: base.clone(),
                                }),
                                exit: false,
                            };
                        }
                    }
                    _ => {}
                }
            }
        }
        LauncherOutput {
            launch: None,
            exit: false,
        }
    }

    fn ensure_visible(&mut self) {
        let top = self.selected as f32 * ROW_H;
        let bottom = top + ROW_H;
        if top < self.scroll {
            self.scroll = top;
        }
        if bottom > self.scroll + LIST_H {
            self.scroll = bottom - LIST_H;
        }
        let max_scroll = (self.view.len() as f32 * ROW_H - LIST_H).max(0.0);
        self.scroll = self.scroll.clamp(0.0, max_scroll);
    }

    fn begin_edit(&mut self) {
        let Some(base) = self.selected_base().cloned() else {
            return;
        };
        let Some(index) = self.list.find_index(&base.name) else {
            return;
        };
        let path = self
            .list
            .bases
            .get(index)
            .and_then(|b| b.connect_path())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.dialog = Some(Dialog::Edit {
            index,
            name: base.name,
            path,
            error: String::new(),
            focus: 0,
        });
    }

    fn delete_selected(&mut self) {
        let Some(base) = self.selected_base().cloned() else {
            return;
        };
        let Some(index) = self.list.find_index(&base.name) else {
            return;
        };
        let removed = self.list.remove(index);
        let keep_name = self
            .view
            .get(self.selected + 1)
            .map(|b| b.name.clone())
            .or_else(|| {
                self.selected
                    .checked_sub(1)
                    .and_then(|i| self.view.get(i))
                    .map(|b| b.name.clone())
            });
        if removed.is_some() {
            let _ = self.persist_list();
            let keep = keep_name.filter(|n| n != &base.name);
            self.rebuild_view(keep.as_deref());
        }
    }

    fn validate_base(&self, name: &str, path: &str) -> Result<(String, PathBuf), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("Укажите наименование информационной базы.".into());
        }
        let path = path.trim().trim_matches('"').trim();
        if path.is_empty() {
            return Err("Укажите каталог или файл информационной базы.".into());
        }
        let raw = Path::new(path);
        let resolved = startup::resolve_base_source(raw)
            .map_err(|e| format!("Информационная база не найдена: {}", e))?;
        Ok((name.to_string(), resolved))
    }

    fn draw_dialog(
        &mut self,
        p: &egui::Painter,
        _ctx: &egui::Context,
        x: f32,
        y: f32,
        events: &[egui::Event],
        pointer: Option<egui::Pos2>,
        clicked: bool,
    ) {
        let Some(dialog_snapshot) = self.dialog.clone() else {
            return;
        };
        // Dialog geometry depends on its kind.
        let (title, height): (String, f32) = match &dialog_snapshot {
            Dialog::Add { .. } => ("Новая информационная база".into(), 238.0),
            Dialog::Edit { .. } => ("Свойства информационной базы".into(), 238.0),
            Dialog::Settings { .. } => ("Настройка списка информационных баз".into(), 252.0),
            Dialog::Link { .. } => ("Переход по ссылке".into(), 176.0),
            Dialog::Message { title, .. } => (title.clone(), 180.0),
        };
        let w = 440.0;
        let dx = x + (WIN_W - w) / 2.0;
        let dy = y + (WIN_H - height) / 2.0;
        let dlg = egui::Rect::from_min_size(egui::pos2(dx, dy), egui::vec2(w, height));
        p.rect_filled(dlg, 0.0, egui::Color32::from_rgb(0xF4, 0xF4, 0xF4));
        p.rect_stroke(
            dlg,
            0.0,
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0x7A, 0x7A, 0x7A)),
            egui::StrokeKind::Inside,
        );
        let title_rect = egui::Rect::from_min_size(egui::pos2(dx, dy), egui::vec2(w, 30.0));
        p.rect_filled(title_rect, 0.0, egui::Color32::from_rgb(0xE9, 0xE9, 0xE9));
        text(p, dx + 12.0, dy + 7.0, &title, 15.0, egui::Color32::from_rgb(0x1A, 0x1A, 0x1A));
        let x_rect = egui::Rect::from_min_size(egui::pos2(dx + w - 30.0, dy), egui::vec2(30.0, 30.0));
        p.text(
            x_rect.center(),
            egui::Align2::CENTER_CENTER,
            "✕",
            egui::FontId::proportional(13.0),
            egui::Color32::from_rgb(0x30, 0x30, 0x30),
        );

        let mut cancel = false;
        let mut confirm = false;
        let mut tab = false;
        for ev in events {
            match ev {
                egui::Event::Key {
                    key: egui::Key::Escape,
                    pressed: true,
                    ..
                } => cancel = true,
                egui::Event::Key {
                    key: egui::Key::Enter,
                    pressed: true,
                    ..
                } => confirm = true,
                egui::Event::Key {
                    key: egui::Key::Tab,
                    pressed: true,
                    ..
                } => tab = true,
                _ => {}
            }
        }

        let ok_rect = egui::Rect::from_min_size(
            egui::pos2(dx + w - 196.0, dy + height - 40.0),
            egui::vec2(86.0, 27.0),
        );
        let cancel_rect = egui::Rect::from_min_size(
            egui::pos2(dx + w - 102.0, dy + height - 40.0),
            egui::vec2(86.0, 27.0),
        );
        let clicked_ok = clicked && pointer.map(|pt| ok_rect.contains(pt)).unwrap_or(false);
        let clicked_cancel = clicked && pointer.map(|pt| cancel_rect.contains(pt)).unwrap_or(false);
        let clicked_x = clicked && pointer.map(|pt| x_rect.contains(pt)).unwrap_or(false);

        match &dialog_snapshot {
            Dialog::Message { text: msg, .. } => {
                for (i, line) in msg.lines().take(5).enumerate() {
                    text(p, dx + 16.0, dy + 44.0 + i as f32 * 18.0, line, 14.0, egui::Color32::from_rgb(0x20, 0x20, 0x20));
                }
                draw_button(p, ok_rect, "ОК", true, pointer);
            }
            Dialog::Add {
                name,
                path,
                error,
                focus,
            } => {
                let mut name = name.clone();
                let mut path = path.clone();
                let mut error = error.clone();
                let mut focus = *focus;
                let name_rect = dialog_input(p, dx, dy, 44.0, "Наименование:", &mut name, focus == 0, events);
                let path_rect = dialog_input(p, dx, dy, 102.0, "Каталог или файл базы:", &mut path, focus == 1, events);
                text(
                    p,
                    dx + 16.0,
                    dy + 150.0,
                    "Каталог с 1Cv8.1CD или файл выгрузки .dt",
                    12.0,
                    egui::Color32::from_rgb(0x70, 0x70, 0x70),
                );
                if !error.is_empty() {
                    text(p, dx + 16.0, dy + 166.0, &error, 13.0, egui::Color32::from_rgb(0xC0, 0x20, 0x20));
                }
                draw_button(p, ok_rect, "ОК", true, pointer);
                draw_button(p, cancel_rect, "Отмена", true, pointer);
                if clicked {
                    if let Some(pt) = pointer {
                        if name_rect.contains(pt) {
                            focus = 0;
                        } else if path_rect.contains(pt) {
                            focus = 1;
                        }
                    }
                }
                if tab {
                    focus = (focus + 1) % 2;
                }
                if confirm || clicked_ok {
                    match self.validate_base(&name, &path) {
                        Ok((n, resolved)) => match self.list.add(&n, &resolved) {
                            Ok(()) => {
                                let _ = self.persist_list();
                                self.rebuild_view(Some(&n));
                                self.scroll = 0.0;
                                self.dialog = None;
                                return;
                            }
                            Err(e) => error = e,
                        },
                        Err(e) => error = e,
                    }
                }
                self.dialog = Some(Dialog::Add {
                    name,
                    path,
                    error,
                    focus,
                });
            }
            Dialog::Edit {
                index,
                name,
                path,
                error,
                focus,
            } => {
                let mut name = name.clone();
                let mut path = path.clone();
                let mut error = error.clone();
                let mut focus = *focus;
                let name_rect = dialog_input(p, dx, dy, 44.0, "Наименование:", &mut name, focus == 0, events);
                let path_rect = dialog_input(p, dx, dy, 102.0, "Каталог или файл базы:", &mut path, focus == 1, events);
                text(
                    p,
                    dx + 16.0,
                    dy + 150.0,
                    "Каталог с 1Cv8.1CD или файл выгрузки .dt",
                    12.0,
                    egui::Color32::from_rgb(0x70, 0x70, 0x70),
                );
                if !error.is_empty() {
                    text(p, dx + 16.0, dy + 166.0, &error, 13.0, egui::Color32::from_rgb(0xC0, 0x20, 0x20));
                }
                draw_button(p, ok_rect, "ОК", true, pointer);
                draw_button(p, cancel_rect, "Отмена", true, pointer);
                if clicked {
                    if let Some(pt) = pointer {
                        if name_rect.contains(pt) {
                            focus = 0;
                        } else if path_rect.contains(pt) {
                            focus = 1;
                        }
                    }
                }
                if tab {
                    focus = (focus + 1) % 2;
                }
                if confirm || clicked_ok {
                    match self.validate_base(&name, &path) {
                        Ok((n, resolved)) => match self.list.update(*index, &n, &resolved) {
                            Ok(()) => {
                                let _ = self.persist_list();
                                self.rebuild_view(Some(&n));
                                self.dialog = None;
                                return;
                            }
                            Err(e) => error = e,
                        },
                        Err(e) => error = e,
                    }
                }
                self.dialog = Some(Dialog::Edit {
                    index: *index,
                    name,
                    path,
                    error,
                    focus,
                });
            }
            Dialog::Settings {
                store,
                work_root,
                error,
                focus,
            } => {
                let mut store = store.clone();
                let mut work_root = work_root.clone();
                let mut error = error.clone();
                let mut focus = *focus;
                let store_rect = dialog_input(p, dx, dy, 44.0, "Файл списка баз (ibases.v8i):", &mut store, focus == 0, events);
                let work_rect = dialog_input(p, dx, dy, 102.0, "Каталог рабочих данных:", &mut work_root, focus == 1, events);
                text(
                    p,
                    dx + 16.0,
                    dy + 150.0,
                    "Пусто в каталоге данных — использовать каталог по умолчанию",
                    12.0,
                    egui::Color32::from_rgb(0x70, 0x70, 0x70),
                );
                if !error.is_empty() {
                    text(p, dx + 16.0, dy + 172.0, &error, 13.0, egui::Color32::from_rgb(0xC0, 0x20, 0x20));
                }
                draw_button(p, ok_rect, "ОК", true, pointer);
                draw_button(p, cancel_rect, "Отмена", true, pointer);
                if clicked {
                    if let Some(pt) = pointer {
                        if store_rect.contains(pt) {
                            focus = 0;
                        } else if work_rect.contains(pt) {
                            focus = 1;
                        }
                    }
                }
                if tab {
                    focus = (focus + 1) % 2;
                }
                if confirm || clicked_ok {
                    let store_trim = store.trim();
                    if store_trim.is_empty() {
                        error = "Укажите файл списка информационных баз.".into();
                    } else {
                        let new_store = PathBuf::from(store_trim);
                        match self.list.save(&new_store) {
                            Ok(()) => {
                                self.store_path = Some(new_store.clone());
                                self.work_root = work_root.trim().to_string();
                                let _ = save_settings(&new_store, &self.work_root);
                                self.dialog = None;
                                return;
                            }
                            Err(e) => error = format!("Не удалось сохранить список: {}", e),
                        }
                    }
                }
                self.dialog = Some(Dialog::Settings {
                    store,
                    work_root,
                    error,
                    focus,
                });
            }
            Dialog::Link { link, error } => {
                let mut link = link.clone();
                let mut error = error.clone();
                let link_rect = dialog_input(p, dx, dy, 46.0, "Ссылка или путь к информационной базе:", &mut link, true, events);
                if !error.is_empty() {
                    text(p, dx + 16.0, dy + 104.0, &error, 13.0, egui::Color32::from_rgb(0xC0, 0x20, 0x20));
                }
                draw_button(p, ok_rect, "ОК", true, pointer);
                draw_button(p, cancel_rect, "Отмена", true, pointer);
                let launch_now = confirm || clicked_ok;
                let _ = link_rect;
                if launch_now {
                    match parse_link_input(&link) {
                        Some(raw) => match startup::resolve_base_source(Path::new(&raw)) {
                            Ok(resolved) => {
                                self.pending_link_launch = Some(resolved);
                                self.dialog = None;
                            }
                            Err(e) => error = format!("Информационная база не найдена: {}", e),
                        },
                        None => error = "Введите ссылку или путь к информационной базе.".into(),
                    }
                }
                if self.dialog.is_some() {
                    self.dialog = Some(Dialog::Link { link, error });
                }
            }
        }

        if clicked_cancel || clicked_x || (cancel && !matches!(self.dialog, Some(Dialog::Message { .. }))) {
            self.dialog = None;
        } else if cancel && matches!(self.dialog, Some(Dialog::Message { .. })) {
            self.dialog = None;
        }
        if clicked_ok && matches!(self.dialog, Some(Dialog::Message { .. })) {
            self.dialog = None;
        }
    }
}

enum IconKind {
    Enterprise,
    Configurator,
}

fn paint_selection(p: &egui::Painter, row: egui::Rect) {
    let half = row.height() / 2.0;
    let top = egui::Rect::from_min_size(row.min, egui::vec2(row.width(), half));
    let bottom = egui::Rect::from_min_size(
        egui::pos2(row.left(), row.top() + half),
        egui::vec2(row.width(), row.height() - half),
    );
    p.rect_filled(top, 0.0, SEL_TOP);
    p.rect_filled(bottom, 0.0, SEL_BOT);
    p.rect_stroke(
        row,
        0.0,
        egui::Stroke::new(1.0, SEL_BORDER),
        egui::StrokeKind::Inside,
    );
}

fn draw_button(
    p: &egui::Painter,
    r: egui::Rect,
    label: &str,
    enabled: bool,
    pointer: Option<egui::Pos2>,
) {
    let hovered = enabled && pointer.map(|pt| r.contains(pt)).unwrap_or(false);
    let (top, bottom, border) = if !enabled {
        (
            egui::Color32::from_rgb(0xF4, 0xF4, 0xF4),
            egui::Color32::from_rgb(0xEC, 0xEC, 0xEC),
            egui::Color32::from_rgb(0xC4, 0xC4, 0xC4),
        )
    } else if hovered {
        (BTN_HOVER_TOP, BTN_HOVER_BOT, egui::Color32::from_rgb(0x6D, 0x9E, 0xD0))
    } else {
        (BTN_TOP, BTN_BOT, BTN_BORDER)
    };
    paint_gradient_button(p, r, top, bottom, border);
    p.text(
        r.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(15.0),
        if enabled {
            egui::Color32::from_rgb(0x11, 0x11, 0x11)
        } else {
            egui::Color32::from_rgb(0x9A, 0x9A, 0x9A)
        },
    );
}

fn paint_gradient_button(
    p: &egui::Painter,
    r: egui::Rect,
    top: egui::Color32,
    bottom: egui::Color32,
    border: egui::Color32,
) {
    let radius = egui::CornerRadius::same(3);
    p.rect_filled(r, radius, bottom);
    let upper = egui::Rect::from_min_size(r.min, egui::vec2(r.width(), r.height() * 0.5));
    p.rect_filled(
        upper,
        egui::CornerRadius {
            nw: 3,
            ne: 3,
            sw: 0,
            se: 0,
        },
        top,
    );
    p.rect_stroke(r, radius, egui::Stroke::new(1.0, border), egui::StrokeKind::Inside);
}

fn draw_launch_button(
    p: &egui::Painter,
    ctx: &egui::Context,
    r: egui::Rect,
    label: &str,
    enabled: bool,
    pointer: Option<egui::Pos2>,
    icon: IconKind,
) {
    let hovered = enabled && pointer.map(|pt| r.contains(pt)).unwrap_or(false);
    let (top, bottom, border) = if !enabled {
        (
            egui::Color32::from_rgb(0xF4, 0xF4, 0xF4),
            egui::Color32::from_rgb(0xEC, 0xEC, 0xEC),
            egui::Color32::from_rgb(0xC4, 0xC4, 0xC4),
        )
    } else if hovered {
        (BTN_HOVER_TOP, BTN_HOVER_BOT, egui::Color32::from_rgb(0x6D, 0x9E, 0xD0))
    } else {
        (BTN_TOP, BTN_BOT, BTN_BORDER)
    };
    paint_gradient_button(p, r, top, bottom, border);
    let cx = r.left() + 19.0;
    let cy = r.center().y;
    let _ = ctx;
    match icon {
        IconKind::Enterprise => {
            let c = egui::Color32::from_rgb(0xD2, 0x26, 0x2B);
            p.circle_filled(egui::pos2(cx, cy), 9.5, c);
            p.circle_stroke(
                egui::pos2(cx, cy),
                9.5,
                egui::Stroke::new(1.0, egui::Color32::from_rgb(0x9E, 0x1B, 0x20)),
            );
            p.text(
                egui::pos2(cx, cy),
                egui::Align2::CENTER_CENTER,
                "1С",
                egui::FontId::proportional(9.5),
                egui::Color32::WHITE,
            );
        }
        IconKind::Configurator => {
            let sq = egui::Rect::from_center_size(egui::pos2(cx, cy), egui::vec2(19.0, 19.0));
            p.rect_filled(sq, egui::CornerRadius::same(2), egui::Color32::from_rgb(0xF6, 0xC9, 0x1E));
            p.rect_stroke(
                sq,
                egui::CornerRadius::same(2),
                egui::Stroke::new(1.0, egui::Color32::from_rgb(0xB8, 0x8E, 0x0C)),
                egui::StrokeKind::Inside,
            );
            p.text(
                sq.center(),
                egui::Align2::CENTER_CENTER,
                "1С",
                egui::FontId::proportional(9.5),
                egui::Color32::from_rgb(0x1A, 0x3A, 0x2A),
            );
        }
    }
    p.text(
        egui::pos2(r.left() + 35.0, r.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(14.0),
        if enabled {
            egui::Color32::from_rgb(0x11, 0x11, 0x11)
        } else {
            egui::Color32::from_rgb(0x9A, 0x9A, 0x9A)
        },
    );
}

/// Draw one labeled dialog input; returns its rect. Text events edit `buf`.
fn dialog_input(
    p: &egui::Painter,
    dx: f32,
    dy: f32,
    top: f32,
    label: &str,
    buf: &mut String,
    focused: bool,
    events: &[egui::Event],
) -> egui::Rect {
    text(p, dx + 16.0, dy + top, label, 14.0, egui::Color32::from_rgb(0x20, 0x20, 0x20));
    let r = egui::Rect::from_min_size(
        egui::pos2(dx + 16.0, dy + top + 19.0),
        egui::vec2(408.0, 25.0),
    );
    p.rect_filled(r, 0.0, egui::Color32::WHITE);
    p.rect_stroke(
        r,
        0.0,
        egui::Stroke::new(
            1.0,
            if focused {
                egui::Color32::from_rgb(0x2A, 0x7F, 0xD4)
            } else {
                egui::Color32::from_rgb(0x7A, 0x7A, 0x7A)
            },
        ),
        egui::StrokeKind::Inside,
    );
    if focused {
        feed_text(buf, events);
    }
    // scroll the text horizontally so the caret/end stays visible
    let glyph_w = 7.5f32;
    let max_chars = ((r.width() - 12.0) / glyph_w).floor().max(1.0) as usize;
    let total = buf.chars().count();
    let shown: String = if total > max_chars {
        buf.chars().skip(total - max_chars).collect()
    } else {
        buf.clone()
    };
    p.with_clip_rect(r.shrink(2.0)).text(
        egui::pos2(r.left() + 5.0, r.center().y),
        egui::Align2::LEFT_CENTER,
        &shown,
        egui::FontId::proportional(14.0),
        egui::Color32::from_rgb(0x10, 0x10, 0x10),
    );
    if focused {
        let caret_x = (r.left() + 5.0 + shown.chars().count() as f32 * glyph_w).min(r.right() - 3.0);
        p.line_segment(
            [
                egui::pos2(caret_x, r.top() + 4.0),
                egui::pos2(caret_x, r.bottom() - 4.0),
            ],
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0x10, 0x10, 0x10)),
        );
    }
    r
}

fn feed_text(buf: &mut String, events: &[egui::Event]) {
    for ev in events {
        match ev {
            egui::Event::Text(t) => {
                for ch in t.chars() {
                    if !ch.is_control() {
                        buf.push(ch);
                    }
                }
            }
            egui::Event::Paste(t) => {
                for ch in t.chars() {
                    if !ch.is_control() {
                        buf.push(ch);
                    }
                }
            }
            egui::Event::Key {
                key: egui::Key::Backspace,
                pressed: true,
                ..
            } => {
                buf.pop();
            }
            _ => {}
        }
    }
}

/// eframe application wrapping the launcher: spawns the selected client and
/// closes the launcher window.
pub struct LauncherApp {
    launcher: Launcher,
}

impl Default for LauncherApp {
    fn default() -> Self {
        LauncherApp::new()
    }
}

impl LauncherApp {
    pub fn new() -> LauncherApp {
        LauncherApp {
            launcher: Launcher::new(),
        }
    }
}

impl eframe::App for LauncherApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let out = self.launcher.take_pending_or_ui(ui);
        if out.exit {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if let Some(req) = out.launch {
            let work_root = self.launcher.work_root_for_spawn();
            let base_path = req
                .base
                .connect_path()
                .unwrap_or_else(|| PathBuf::from(&req.base.connect));
            // Validate before spawning so the user sees the error in the launcher.
            match startup::resolve_base_source(&base_path) {
                Ok(resolved) => {
                    let work = work_root
                        .as_ref()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    match spawn_child(req.mode, &resolved, &[("REMOVE1C_WORK", work.as_str())]) {
                        Ok(()) => {
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        Err(e) => {
                            self.launcher
                                .show_message("Ошибка запуска", &format!("Не удалось запустить приложение:\n{}", e));
                        }
                    }
                }
                Err(e) => {
                    self.launcher.show_message(
                        "Информационная база не найдена",
                        &format!("{}\n{}", req.base.name, e),
                    );
                }
            }
        }
        ui.ctx().request_repaint_after(Duration::from_millis(120));
    }
}

// `pending_link_launch` field support: declared separately to keep the large
// `Launcher` literal above readable.
impl Launcher {
    fn take_pending_or_ui(&mut self, ui: &mut egui::Ui) -> LauncherOutput {
        let pending = self.pending_link_launch.take();
        if let Some(resolved) = pending {
            let base = InfoBase::new_file("Переход по ссылке", &resolved);
            return LauncherOutput {
                launch: Some(LaunchRequest {
                    mode: LaunchMode::Enterprise,
                    base,
                }),
                exit: false,
            };
        }
        self.ui(ui)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_input_parses_1c_connect_and_plain_paths() {
        assert_eq!(
            parse_link_input(r#"File="C:\Users\victor\Documents\InfoBase15";"#),
            Some(r"C:\Users\victor\Documents\InfoBase15".to_string())
        );
        assert_eq!(
            parse_link_input(r#"  file="C:\Base With Space";  "#),
            Some(r"C:\Base With Space".to_string())
        );
        assert_eq!(
            parse_link_input(r#"C:\Users\victor\Documents\InfoBase15"#),
            Some(r"C:\Users\victor\Documents\InfoBase15".to_string())
        );
        assert_eq!(parse_link_input("   "), None);
        assert_eq!(parse_link_input(r#"File="";"#), None);
    }

    #[test]
    fn row_hit_testing_accounts_for_scroll_and_top_offset() {
        assert_eq!(row_at_y(79.0, 0.0, 78.0), None);
        assert_eq!(row_at_y(79.0, 0.0, 79.0), Some(0));
        assert_eq!(row_at_y(79.0, 0.0, 79.0 + ROW_H - 0.1), Some(0));
        assert_eq!(row_at_y(79.0, 0.0, 79.0 + ROW_H), Some(1));
        assert_eq!(row_at_y(79.0, 58.0, 79.0), Some(2));
    }

    #[test]
    fn launcher_geometry_matches_the_518x458_reference() {
        assert!((WIN_W - 518.0).abs() < 0.01);
        assert!((WIN_H - 458.0).abs() < 0.01);
        assert!(LIST_Y + LIST_H < 382.0, "path label sits below the list");
        assert!(BTN_X + BTN_W <= WIN_W, "right buttons fit the window");
        assert!(416.0 + 14.0 < WIN_H, "checkbox fits the window");
        assert!(408.0 + BTN_H <= WIN_H, "exit button fits the window");
    }
}
