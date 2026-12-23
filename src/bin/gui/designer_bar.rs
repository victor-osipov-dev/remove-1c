use super::*;

impl App {
    /// Execute a configurator menu-bar / toolbar command.
    pub(super) fn run_bar_action(&mut self, action: BarAction, now: f64) {
        match action {
            BarAction::New => self.do_file_action(FileAction::New, now),
            BarAction::Open => self.do_file_action(FileAction::Open, now),
            BarAction::Save => self.do_file_action(FileAction::Save, now),
            BarAction::Cut => {
                if self.designer_focus.is_some() {
                    self.designer_clipboard = self.designer_edit.clone();
                    self.designer_edit.clear();
                    self.notify("Вырезано в буфер обмена", now);
                } else {
                    self.notify("Вырежьте текст в поле ввода (двойной клик по свойству)", now);
                }
            }
            BarAction::Copy => {
                if self.designer_focus.is_some() {
                    self.designer_clipboard = self.designer_edit.clone();
                    self.notify("Скопировано в буфер обмена", now);
                } else {
                    let label = self
                        .designer_rows_cached()
                        .iter()
                        .find(|r| r.key == self.designer_sel)
                        .map(|r| r.label.clone());
                    if let Some(label) = label {
                        self.designer_clipboard = label;
                        self.notify("Имя элемента скопировано в буфер обмена", now);
                    } else {
                        self.notify("Нечего копировать", now);
                    }
                }
            }
            BarAction::Paste => {
                if self.designer_focus.is_some() {
                    let text = self.designer_clipboard.clone();
                    let module = self
                        .designer_focus
                        .as_ref()
                        .map(|(_, f)| f.is_module())
                        .unwrap_or(false);
                    if module {
                        self.designer_edit.push_str(&text);
                    } else {
                        self.designer_edit
                            .extend(text.chars().filter(|c| !c.is_control()));
                    }
                    self.notify("Вставлено; Enter — применить", now);
                } else {
                    self.notify("Нет активного поля ввода для вставки", now);
                }
            }
            BarAction::Print | BarAction::PrintPreview | BarAction::DocList => {
                let tree = self.config_tree_text();
                if let Some(path) = self.write_export("config-print.txt", &tree, now) {
                    self.module_messages = tree.lines().map(str::to_string).collect();
                    if matches!(action, BarAction::PrintPreview | BarAction::DocList) {
                        self.messages_window_open = true;
                    }
                    self.notify(
                        format!("Дерево конфигурации выведено: {}", path.display()),
                        now,
                    );
                }
            }
            BarAction::ExportConfig => {
                let Some(project) = self.project.as_ref() else {
                    self.notify("Нет открытого проекта", now);
                    return;
                };
                let text = project.model.save_to_str();
                if let Some(path) = self.write_export("config-export.txt", &text, now) {
                    self.notify(
                        format!("Конфигурация выгружена: {}", path.display()),
                        now,
                    );
                }
            }
            BarAction::Undo => self.undo_model(now),
            BarAction::Redo => self.redo_model(now),
            BarAction::Find => {
                self.designer_search_focus = true;
                self.designer_focus = None;
                self.designer_edit.clear();
            }
            BarAction::FindNext => self.find_next_in_tree(true, now),
            BarAction::FindPrev => self.find_next_in_tree(false, now),
            BarAction::Windows | BarAction::Messages => {
                self.messages_window_open = !self.messages_window_open;
            }
            BarAction::Person => {
                self.notify("Пользователь: Администратор (демо)", now);
            }
            BarAction::Help => self.designer_help = true,
            BarAction::Info => self.designer_about = true,
            BarAction::ApplyConfig => self.do_file_action(FileAction::ApplyConfig, now),
            BarAction::LaunchEnterprise => self.launch_enterprise(now),
            BarAction::CheckConfig => {
                let Some(project) = self.project.as_ref() else {
                    self.notify("Нет открытого проекта", now);
                    return;
                };
                let report =
                    remove_1c::designer::check::check_model_to_string(&project.model);
                let has_issues = remove_1c::designer::check::has_errors(
                    &remove_1c::designer::check::check_model(&project.model),
                );
                self.module_messages = report.lines().map(str::to_string).collect();
                self.messages_window_open = true;
                self.notify(
                    if has_issues {
                        "Проверка конфигурации: найдены ошибки (см. окно «Сообщения»)"
                    } else {
                        "Проверка конфигурации: ошибок не найдено"
                    },
                    now,
                );
            }
            BarAction::QueryCtor => self.query_window_open = !self.query_window_open,
            BarAction::Debugger => self.debug_window_open = !self.debug_window_open,
            BarAction::LoadExtensions => self.reload_project_form_extensions(now),
            BarAction::OpenConfig => {
                self.config_open = true;
                self.ensure_project();
                self.designer_expanded.insert("root".into());
                self.tree_cache_sig = 0;
                self.notify("Конфигурация открыта", now);
            }
            BarAction::CloseConfig => {
                if self.try_commit_focus(now) {
                    self.config_open = false;
                    self.editor_actions_menu = false;
                    self.designer_search_focus = false;
                }
            }
            BarAction::SupportSettings => {
                self.support_choice = [self.support_state, self.support_state];
                self.support_dialog_open = true;
            }
            BarAction::StorageSettings => {
                settings_window::open();
            }
        }
    }

    pub(super) fn launch_enterprise(&mut self, now: f64) {
        if self.project.is_none() {
            self.notify("Нет открытого проекта", now);
            return;
        }
        // Base-backed configuration: save the project into the per-base work
        // directory (where the enterprise client picks it up as project.txt)
        // and open the enterprise client in a separate window, like real 1C.
        if let Some(raw) = self.source_path.clone() {
            let raw_path = Path::new(&raw);
            let resolved = remove_1c::startup::resolve_base_source(raw_path)
                .unwrap_or_else(|_| raw_path.to_path_buf());
            let dir = remove_1c::startup::work_dir_for(&resolved);
            let text = match self.project.as_ref() {
                Some(project) => project.model.save_to_str(),
                None => return,
            };
            if let Err(e) = std::fs::create_dir_all(&dir)
                .and_then(|_| std::fs::write(dir.join("project.txt"), text))
            {
                self.notify(format!("Не удалось сохранить проект для запуска: {}", e), now);
                return;
            }
            self.persist_data_snapshot();
            match launcher::spawn_child(launcher::LaunchMode::Enterprise, raw_path, &[]) {
                Ok(()) => self.notify(
                    "Предприятие запущено: конфигурация применена, окно предприятия открыто",
                    now,
                ),
                Err(e) => self.notify(format!("Не удалось запустить предприятие: {}", e), now),
            }
            return;
        }
        // Demo session without a base file: run in this window on a new DB.
        let (model, name) = match self.project.as_ref() {
            Some(project) => (project.model.clone(), project.name()),
            None => return,
        };
        match Session::from_model(&model) {
            Ok(session) => {
                self.session = session;
                self.enter_enterprise_mode();
                self.toast_lines = Some((
                    "Запущено предприятие".to_string(),
                    format!("Конфигурация: {}", name),
                    now,
                ));
            }
            Err(e) => self.notify(format!("Не удалось запустить предприятие: {}", e), now),
        }
    }


    /// Project menu rows: fixed commands, then the recent list (newest first).
    pub(super) fn designer_file_rows(&self) -> Vec<FileRow> {
        let mut rows = vec![
            FileRow::Action(FileAction::New, "Создать проект".into()),
            FileRow::Action(FileAction::Open, "Открыть проект...".into()),
            FileRow::Sep,
            FileRow::Action(FileAction::Save, "Сохранить".into()),
            FileRow::Action(FileAction::SaveAs, "Сохранить как...".into()),
            FileRow::Sep,
            FileRow::Header("Недавние проекты".into()),
        ];
        if self.recent.is_empty() {
            rows.push(FileRow::Hint("нет недавних проектов".into()));
        } else {
            for path in self.recent.items() {
                rows.push(FileRow::Action(
                    FileAction::OpenRecent(path.clone()),
                    ellipsize(&path.to_string_lossy(), 52),
                ));
            }
        }
        // Database/launch commands are appended last so every existing row
        // keeps its measured position.
        rows.push(FileRow::Sep);
        rows.push(FileRow::Action(
            FileAction::ApplyConfig,
            "Применить конфигурацию базы данных".into(),
        ));
        rows.push(FileRow::Action(
            FileAction::SaveConfigToBase,
            "Сохранить конфигурацию в базу...".into(),
        ));
        rows.push(FileRow::Action(
            FileAction::LaunchEnterprise,
            "Предприятие".into(),
        ));
        rows
    }

    pub(super) fn designer_file_menu_rect(&self, x: f32, y: f32) -> egui::Rect {
        let height: f32 = self
            .designer_file_rows()
            .iter()
            .map(|row| match row {
                FileRow::Sep => MENU_SEP_H,
                _ => MENU_ROW_H,
            })
            .sum();
        egui::Rect::from_min_size(
            egui::pos2(x + 8.0, y + 45.0),
            egui::vec2(FILE_MENU_W, height + 4.0),
        )
    }

    pub(super) fn designer_file_row_at(&self, pos: egui::Pos2, rect: egui::Rect) -> Option<FileAction> {
        if !rect.contains(pos) {
            return None;
        }
        let mut top = rect.top() + 2.0;
        for row in self.designer_file_rows() {
            let height = match row {
                FileRow::Sep => MENU_SEP_H,
                _ => MENU_ROW_H,
            };
            let row_rect = egui::Rect::from_min_size(
                egui::pos2(rect.left(), top),
                egui::vec2(rect.width(), height),
            );
            if row_rect.contains(pos) {
                return match row {
                    FileRow::Action(action, _) => Some(action),
                    _ => None,
                };
            }
            top += height;
        }
        None
    }

    pub(super) fn draw_designer_file_menu(
        &self,
        p: &egui::Painter,
        x: f32,
        y: f32,
        pointer: Option<egui::Pos2>,
    ) {
        let rect = self.designer_file_menu_rect(x, y);
        p.rect_filled(rect, 0.0, egui::Color32::WHITE);
        p.rect_stroke(
            rect,
            0.0,
            egui::Stroke::new(1.0, MENU_BORDER),
            egui::StrokeKind::Inside,
        );
        let mut top = rect.top() + 2.0;
        for row in self.designer_file_rows() {
            match row {
                FileRow::Sep => {
                    p.line_segment(
                        [
                            egui::pos2(rect.left() + 4.0, top + MENU_SEP_H / 2.0),
                            egui::pos2(rect.right() - 4.0, top + MENU_SEP_H / 2.0),
                        ],
                        egui::Stroke::new(1.0, MENU_SEP),
                    );
                    top += MENU_SEP_H;
                }
                FileRow::Header(label) => {
                    text(p, rect.left() + 8.0, top + 6.0, &label, 12.0, MENU_HINT);
                    top += MENU_ROW_H;
                }
                FileRow::Hint(label) => {
                    text(
                        p,
                        rect.left() + 16.0,
                        top + 6.0,
                        &label,
                        13.0,
                        MENU_DISABLED,
                    );
                    top += MENU_ROW_H;
                }
                FileRow::Action(action, label) => {
                    let row_rect = egui::Rect::from_min_size(
                        egui::pos2(rect.left(), top),
                        egui::vec2(rect.width(), MENU_ROW_H),
                    );
                    if pointer.map(|pt| row_rect.contains(pt)).unwrap_or(false) {
                        p.rect_filled(row_rect, 0.0, SEL_FILL);
                    }
                    text(p, rect.left() + 8.0, top + 6.0, &label, 13.0, egui::Color32::BLACK);
                    let hint = file_action_hint(&action);
                    if !hint.is_empty() {
                        p.text(
                            egui::pos2(rect.right() - 8.0, top + 6.0),
                            egui::Align2::RIGHT_TOP,
                            hint,
                            egui::FontId::proportional(12.0),
                            MENU_HINT,
                        );
                    }
                    top += MENU_ROW_H;
                }
            }
        }
    }

    pub(super) fn draw_bar_menu(
        &self,
        p: &egui::Painter,
        idx: usize,
        x: f32,
        y: f32,
        pointer: Option<egui::Pos2>,
    ) {
        let rect = bar_menu_rect(idx, x, y);
        p.rect_filled(rect, 0.0, egui::Color32::WHITE);
        p.rect_stroke(
            rect,
            0.0,
            egui::Stroke::new(1.0, MENU_BORDER),
            egui::StrokeKind::Inside,
        );
        let mut top = rect.top() + 2.0;
        for (label, action) in bar_menu_rows(idx) {
            match action {
                None => {
                    p.line_segment(
                        [
                            egui::pos2(rect.left() + 4.0, top + MENU_SEP_H / 2.0),
                            egui::pos2(rect.right() - 4.0, top + MENU_SEP_H / 2.0),
                        ],
                        egui::Stroke::new(1.0, MENU_SEP),
                    );
                    top += MENU_SEP_H;
                }
                Some(act) => {
                    let row = egui::Rect::from_min_size(
                        egui::pos2(rect.left(), top),
                        egui::vec2(rect.width(), MENU_ROW_H),
                    );
                    if pointer.map(|pt| row.contains(pt)).unwrap_or(false) {
                        p.rect_filled(row, 0.0, SEL_FILL);
                    }
                    text(p, rect.left() + 8.0, top + 6.0, label, 13.0, egui::Color32::BLACK);
                    let hint = bar_action_hint(act);
                    if !hint.is_empty() {
                        p.text(
                            egui::pos2(rect.right() - 8.0, top + 6.0),
                            egui::Align2::RIGHT_TOP,
                            hint,
                            egui::FontId::proportional(12.0),
                            MENU_HINT,
                        );
                    }
                    top += MENU_ROW_H;
                }
            }
        }
    }

    pub(super) fn draw_support_dialog(&self, p: &egui::Painter, x: f32, y: f32, w: f32, bottom: f32) {
        let dlg = support_dialog_rect(x, y, w, bottom);
        let bg = egui::Color32::from_rgb(0xF0, 0xF0, 0xF0);
        let border = egui::Color32::from_rgb(0xA0, 0xA0, 0xA0);
        let text_col = egui::Color32::from_rgb(0x1E, 0x1E, 0x1E);
        let disabled = egui::Color32::from_rgb(0x9A, 0x92, 0x6A);
        // window body + frame
        p.rect_filled(dlg, 0.0, bg);
        p.rect_stroke(
            dlg,
            0.0,
            egui::Stroke::new(1.0, border),
            egui::StrokeKind::Inside,
        );
        text(
            p,
            dlg.left() + 10.0,
            dlg.top() + 5.0,
            "Настройка правил поддержки",
            12.0,
            text_col,
        );
        // close X
        let cx = dlg.right() - 16.0;
        let cy = dlg.top() + 14.0;
        let cs = egui::Stroke::new(1.2, text_col);
        p.line_segment([egui::pos2(cx - 4.0, cy - 4.0), egui::pos2(cx + 4.0, cy + 4.0)], cs);
        p.line_segment([egui::pos2(cx + 4.0, cy - 4.0), egui::pos2(cx - 4.0, cy + 4.0)], cs);

        let groups = [
            "Объекты с правилом \"Изменения разрешены\"",
            "Объекты с правилом \"Изменения не рекомендуются\"",
        ];
        let options = [
            "Объект поставщика не редактируется",
            "Объект поставщика редактируется с сохранением поддержки",
            "Объект поставщика снят с поддержки",
        ];
        let edge = egui::Color32::from_rgb(0xC8, 0xC8, 0xC8);
        let group_fill = egui::Color32::from_rgb(0xF0, 0xF0, 0xF0);
        for group in 0..2usize {
            let gy = dlg.top() + 66.0 + group as f32 * 134.0;
            let gb = egui::Rect::from_min_size(
                egui::pos2(dlg.left() + 10.0, gy),
                egui::vec2(dlg.width() - 20.0, 112.0),
            );
            p.rect_stroke(gb, 0.0, egui::Stroke::new(1.0, edge), egui::StrokeKind::Inside);
            // group caption interrupts the top border
            let cap = p.layout_no_wrap(
                groups[group].to_string(),
                egui::FontId::proportional(12.0),
                text_col,
            );
            let cap_w = cap.size().x + 8.0;
            p.rect_filled(
                egui::Rect::from_min_size(
                    egui::pos2(gb.left() + 12.0, gy - 8.0),
                    egui::vec2(cap_w, 16.0),
                ),
                0.0,
                group_fill,
            );
            p.galley(egui::pos2(gb.left() + 16.0, gy - 8.0), cap, text_col);
            for idx in 0..3usize {
                let rr = support_radio_rect(dlg, group, idx);
                let selected = self.support_choice[group] as usize == idx;
                let center = egui::pos2(rr.left() + 8.0, rr.center().y);
                p.circle_stroke(center, 6.0, egui::Stroke::new(1.2, egui::Color32::from_rgb(0x7A, 0x7A, 0x7A)));
                if selected {
                    p.circle_filled(center, 3.0, egui::Color32::from_rgb(0x1C, 0x6B, 0xD0));
                }
                // tiny support glyph left of the radio (lock / yellow dot)
                let glyph_col = match idx {
                    0 => egui::Color32::from_rgb(0x8B, 0x8B, 0x8B),
                    1 => egui::Color32::from_rgb(0xE8, 0xC4, 0x3A),
                    _ => egui::Color32::from_rgb(0xC9, 0xC9, 0xC9),
                };
                p.rect_filled(
                    egui::Rect::from_min_size(
                        egui::pos2(rr.left() - 14.0, rr.center().y - 4.0),
                        egui::vec2(8.0, 8.0),
                    ),
                    0.0,
                    glyph_col,
                );
                text(
                    p,
                    rr.left() + 22.0,
                    rr.top() + 2.0,
                    options[idx],
                    12.0,
                    if idx == 2 { disabled } else { text_col },
                );
            }
        }
        // buttons
        let (ok, cancel, help) = support_button_rects(dlg);
        for (rect, label) in [(ok, "OK"), (cancel, "Отмена"), (help, "Справка")] {
            let g = egui::Rect::from_min_size(rect.min + egui::vec2(0.0, 1.0), rect.size());
            p.rect_filled(g, egui::CornerRadius::same(2), egui::Color32::from_rgb(0xD2, 0xD2, 0xD2));
            p.rect_filled(rect, egui::CornerRadius::same(2), egui::Color32::from_rgb(0xEC, 0xEC, 0xEC));
            p.rect_stroke(
                rect,
                egui::CornerRadius::same(2),
                egui::Stroke::new(1.0, egui::Color32::from_rgb(0x8A, 0x8A, 0x8A)),
                egui::StrokeKind::Inside,
            );
            let gal = p.layout_no_wrap(label.to_string(), egui::FontId::proportional(12.0), text_col);
            p.galley(
                rect.center() - gal.size() / 2.0,
                gal,
                text_col,
            );
        }
    }

    pub(super) fn draw_designer_info_dialog(
        &self,
        p: &egui::Painter,
        x: f32,
        y: f32,
        w: f32,
        bottom: f32,
    ) {
        let dlg = designer_info_rect(x, y, w, bottom);
        let gray = egui::Color32::from_rgb(0xCC, 0xCC, 0xCC);
        p.rect_filled(dlg, 0.0, egui::Color32::from_rgb(252, 250, 235));
        p.rect_stroke(
            dlg,
            0.0,
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0x80, 0x80, 0x80)),
            egui::StrokeKind::Inside,
        );
        let header = egui::Rect::from_min_size(dlg.min, egui::vec2(dlg.width(), 24.0));
        p.rect_filled(header, 0.0, gray);
        let title = if self.designer_about {
            "О программе remove-1c"
        } else {
            "Справка по конфигуратору"
        };
        text(p, dlg.left() + 8.0, dlg.top() + 5.0, title, 13.0, egui::Color32::BLACK);
        let lines: Vec<&str> = if self.designer_about {
            vec![
                "remove-1c — независимый экспериментальный проект на Rust",
                "для работы с форматами данных и структурами метаданных 1С.",
                "Не является официальным продуктом и не аффилирован с фирмой «1С».",
                "Поставляется «как есть» (AS IS), без каких-либо гарантий.",
                "",
                "Полный цикл: лаунчер → конфигуратор → предприятие.",
                "Конфигуратор: правка объектов, реквизитов, форм, модулей,",
                "запуск предприятия (F5) с применением конфигурации.",
                "Предприятие: справочники, документы, проведение, регистры,",
                "данные сохраняются в рабочем каталоге базы.",
            ]
        } else {
            vec![
                "F5 — запустить предприятие с текущей конфигурацией",
                "F2 — конструктор, F3 — отладчик, F4 — сообщения, F6 — консоль запросов",
                "Ctrl+N — новый проект, Ctrl+O — открыть, Ctrl+S — сохранить",
                "Ctrl+Z / Ctrl+Y — отменить / повторить, Ctrl+F — поиск по дереву",
                "Ctrl+Alt+M — фокус в поле поиска по дереву",
                "Ctrl+Shift+M — настройки хранилища и памяти",
                "",
                "Дерево конфигурации: двойной клик открывает свойства объекта.",
                "Кнопка «Действия» — добавить объект, удалить объект,",
                "загрузить расширения форм.",
                "Свойства: Enter — применить, Ctrl+Enter — применить модуль.",
                "",
                "Запуск предприятия сохраняет проект в рабочий каталог базы",
                "(project.txt) и открывает предприятие отдельным окном.",
            ]
        };
        let mut ly = dlg.top() + 36.0;
        for line in lines {
            text(p, dlg.left() + 14.0, ly, line, 13.0, egui::Color32::from_rgb(0x20, 0x20, 0x20));
            ly += 20.0;
        }
        let ok = egui::Rect::from_min_size(
            egui::pos2(dlg.right() - 110.0, dlg.bottom() - 38.0),
            egui::vec2(92.0, 26.0),
        );
        btn(p, ok, "Закрыть", egui::Color32::WHITE, BTN_BORDER, false);
    }

    pub(super) fn draw_path_dialog(
        &self,
        p: &egui::Painter,
        x: f32,
        y: f32,
        w: f32,
        bottom: f32,
    ) {
        let Some(dialog) = &self.path_dialog else {
            return;
        };
        let rect = path_dialog_rect(x, y, w, bottom);
        let gray = egui::Color32::from_rgb(0xCC, 0xCC, 0xCC);
        p.rect_filled(rect, 0.0, egui::Color32::from_rgb(252, 250, 235));
        p.rect_stroke(
            rect,
            0.0,
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0x80, 0x80, 0x80)),
            egui::StrokeKind::Inside,
        );
        let header = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width(), 22.0));
        p.rect_filled(header, 0.0, gray);
        let title = match dialog.action {
            DialogAction::Open => "Открыть проект",
            DialogAction::SaveAs => "Сохранить проект как",
            DialogAction::SaveConfigToBase => "Сохранить конфигурацию в базу",
        };
        let label = match dialog.action {
            DialogAction::SaveConfigToBase => "Путь к файлу копии базы:",
            DialogAction::Open | DialogAction::SaveAs => "Путь к файлу проекта:",
        };
        text(p, header.left() + 6.0, header.top() + 4.0, title, 13.0, egui::Color32::BLACK);
        text(
            p,
            rect.left() + 12.0,
            rect.top() + 30.0,
            label,
            13.0,
            egui::Color32::BLACK,
        );
        let input = path_dialog_input_rect(rect);
        p.rect_filled(input, 0.0, egui::Color32::WHITE);
        p.rect_stroke(
            input,
            0.0,
            egui::Stroke::new(1.0, BTN_BORDER_A0),
            egui::StrokeKind::Inside,
        );
        let shown = ellipsize(&dialog.text, 72);
        text(p, input.left() + 4.0, input.top() + 3.0, &shown, 13.0, egui::Color32::BLACK);
        let caret_x = input.left()
            + 4.0
            + p.layout_no_wrap(
                shown,
                egui::FontId::proportional(13.0),
                egui::Color32::BLACK,
            )
            .size()
            .x;
        p.line_segment(
            [
                egui::pos2(caret_x + 1.0, input.top() + 3.0),
                egui::pos2(caret_x + 1.0, input.bottom() - 3.0),
            ],
            egui::Stroke::new(1.0, egui::Color32::BLACK),
        );
        if let Some(error) = &dialog.error {
            text(
                p,
                rect.left() + 12.0,
                rect.top() + 74.0,
                &ellipsize(error, 76),
                12.0,
                egui::Color32::from_rgb(0xC0, 0x00, 0x00),
            );
        }
        btn(
            p,
            path_dialog_ok_rect(rect),
            "OK",
            egui::Color32::WHITE,
            BTN_BORDER,
            false,
        );
        btn(
            p,
            path_dialog_cancel_rect(rect),
            "Отмена",
            egui::Color32::WHITE,
            BTN_BORDER,
            false,
        );
    }


    /// Measured-style «Действия» menu of the configuration tree (same white
    /// menu, #A0A0A0 border and 29px rows as the project menu).
    pub(super) fn draw_designer_actions_menu(
        &self,
        p: &egui::Painter,
        x: f32,
        y: f32,
        pointer: Option<egui::Pos2>,
    ) {
        let rect = designer_actions_menu_rect(x, y);
        p.rect_filled(rect, 0.0, egui::Color32::WHITE);
        p.rect_stroke(
            rect,
            0.0,
            egui::Stroke::new(1.0, MENU_BORDER),
            egui::StrokeKind::Inside,
        );
        let mut top = rect.top() + 2.0;
        for row in designer_action_rows(self.selected_designer_object().is_some()) {
            match row {
                DesignerMenuRow::Sep => {
                    p.line_segment(
                        [
                            egui::pos2(rect.left() + 4.0, top + MENU_SEP_H / 2.0),
                            egui::pos2(rect.right() - 4.0, top + MENU_SEP_H / 2.0),
                        ],
                        egui::Stroke::new(1.0, MENU_SEP),
                    );
                    top += MENU_SEP_H;
                }
                DesignerMenuRow::Action(_, label, enabled) => {
                    let row_rect = egui::Rect::from_min_size(
                        egui::pos2(rect.left(), top),
                        egui::vec2(rect.width(), MENU_ROW_H),
                    );
                    if enabled
                        && pointer.map(|pt| row_rect.contains(pt)).unwrap_or(false)
                    {
                        p.rect_filled(row_rect, 0.0, SEL_FILL);
                    }
                    let color = if enabled {
                        egui::Color32::BLACK
                    } else {
                        MENU_DISABLED
                    };
                    text(p, rect.left() + 8.0, top + 6.0, label, 13.0, color);
                    top += MENU_ROW_H;
                }
            }
        }
    }


    /// Measured-style confirmation before deleting an object (same 340x150
    /// dialog and Да/Нет/Отмена buttons as the apply confirmation).
    pub(super) fn draw_designer_delete_confirm(
        &self,
        p: &egui::Painter,
        x: f32,
        y: f32,
        w: f32,
        bottom: f32,
        kind: &ObjectKind,
        name: &str,
    ) {
        let r = apply_confirm_rects(egui::pos2(x, y), w, bottom - y);
        p.rect_filled(r.dlg, 0.0, egui::Color32::WHITE);
        p.rect_stroke(
            r.dlg,
            0.0,
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0xA5, 0xA5, 0xA5)),
            egui::StrokeKind::Inside,
        );
        text(
            p,
            r.dlg.left() + 16.0,
            r.dlg.top() + 22.0,
            "Удаление объекта",
            13.0,
            egui::Color32::BLACK,
        );
        text(
            p,
            r.dlg.left() + 16.0,
            r.dlg.top() + 44.0,
            &delete_object_prompt(kind, name),
            12.0,
            MENU_HINT,
        );
        text(
            p,
            r.dlg.left() + 16.0,
            r.dlg.top() + 64.0,
            "Реквизиты и формы объекта тоже будут удалены.",
            11.0,
            MENU_HINT,
        );
        p.rect_stroke(
            egui::Rect::from_min_size(
                egui::pos2(r.yes.left() - 3.0, r.yes.top() - 3.0),
                egui::vec2(r.yes.width() + 6.0, r.yes.height() + 6.0),
            ),
            0.0,
            egui::Stroke::new(1.0, FOCUS_YELLOW),
            egui::StrokeKind::Inside,
        );
        btn(
            p,
            r.yes,
            "Да",
            egui::Color32::from_rgb(0xFC, 0xE4, 0x1E),
            egui::Color32::from_rgb(0xAA, 0x96, 0x00),
            false,
        );
        btn(p, r.no, "Нет", egui::Color32::WHITE, BTN_BORDER, false);
        btn(p, r.cancel, "Отмена", egui::Color32::WHITE, BTN_BORDER, false);
    }


    /// Measured-style confirmation before applying the configuration
    /// (same 340x150 white dialog, #A5A5A5 border and Да/Нет/Отмена buttons as
    /// the close confirmation).
    pub(super) fn draw_apply_confirm(&self, p: &egui::Painter, x: f32, y: f32, w: f32, bottom: f32) {
        let lines = apply_preview_lines(&self.apply_preview, self.apply_destructive_confirm);
        let r = apply_confirm_rects_for_lines(egui::pos2(x, y), w, bottom - y, lines.len());
        p.rect_filled(r.dlg, 0.0, egui::Color32::WHITE);
        p.rect_stroke(
            r.dlg,
            0.0,
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0xA5, 0xA5, 0xA5)),
            egui::StrokeKind::Inside,
        );
        text(
            p,
            r.dlg.left() + 16.0,
            r.dlg.top() + 22.0,
            "Применить конфигурацию к базе данных?",
            13.0,
            egui::Color32::BLACK,
        );
        let name = self
            .project
            .as_ref()
            .map(|project| project.name())
            .unwrap_or_default();
        text(
            p,
            r.dlg.left() + 16.0,
            r.dlg.top() + 44.0,
            &ellipsize(&name, 52),
            12.0,
            MENU_HINT,
        );
        draw_radio_row(
            p,
            r.merge,
            "Слить с базой",
            self.apply_mode == ApplyMode::Merge,
        );
        draw_radio_row(
            p,
            r.full,
            "Полная синхронизация",
            self.apply_mode == ApplyMode::Full,
        );
        // Preview: one line per non-zero count in gray, the destructive
        // warning (or its confirmation request) and a preview error in red.
        for (i, (line, red)) in lines.iter().enumerate() {
            let color = if *red {
                egui::Color32::from_rgb(0xC0, 0x00, 0x00)
            } else {
                MENU_HINT
            };
            text(
                p,
                r.dlg.left() + 16.0,
                r.dlg.top() + APPLY_PREVIEW_TOP + i as f32 * APPLY_PREVIEW_LINE_H,
                line,
                11.0,
                color,
            );
        }
        let yes_enabled = self.apply_preview.error.is_none();
        if yes_enabled {
            p.rect_stroke(
                egui::Rect::from_min_size(
                    egui::pos2(r.yes.left() - 3.0, r.yes.top() - 3.0),
                    egui::vec2(r.yes.width() + 6.0, r.yes.height() + 6.0),
                ),
                0.0,
                egui::Stroke::new(1.0, FOCUS_YELLOW),
                egui::StrokeKind::Inside,
            );
            btn(
                p,
                r.yes,
                "Да",
                egui::Color32::from_rgb(0xFC, 0xE4, 0x1E),
                egui::Color32::from_rgb(0xAA, 0x96, 0x00),
                false,
            );
        } else {
            // Disabled Да: same measured box, gray label, no focus frame.
            p.rect_filled(r.yes, 0.0, egui::Color32::WHITE);
            p.rect_stroke(r.yes, 0.0, egui::Stroke::new(1.0, BTN_BORDER), egui::StrokeKind::Inside);
            p.text(
                r.yes.center(),
                egui::Align2::CENTER_CENTER,
                "Да",
                egui::FontId::proportional(13.0),
                MENU_DISABLED,
            );
        }
        btn(p, r.no, "Нет", egui::Color32::WHITE, BTN_BORDER, false);
        btn(p, r.cancel, "Отмена", egui::Color32::WHITE, BTN_BORDER, false);
    }


    /// Transient toast (same measured box as the enterprise one): white 290x76
    /// at right-300/bottom-92, border #FFC733, "ⓘ" glyph, first line black,
    /// second line blue, expires after 4 s.
    pub(super) fn draw_toast(
        &mut self,
        p: &egui::Painter,
        base: egui::Pos2,
        w: f32,
        bottom: f32,
        now: f64,
        ctx: &egui::Context,
    ) {
        let Some((line1, line2, start)) = self.toast_lines.clone() else {
            return;
        };
        if now - start >= 4.0 {
            self.toast_lines = None;
            return;
        }
        let remaining = 4.0 - (now - start);
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(remaining.max(0.0)));
        let tr = egui::Rect::from_min_size(
            egui::pos2(base.x + w - 300.0, bottom - 92.0),
            egui::vec2(290.0, 76.0),
        );
        let is_error = line1 == "Ошибка";
        let border = if is_error {
            egui::Color32::from_rgb(0xE0, 0x66, 0x66)
        } else {
            egui::Color32::from_rgb(0xFF, 0xC7, 0x33)
        };
        p.rect_filled(tr, 0.0, egui::Color32::WHITE);
        p.rect_stroke(
            tr,
            0.0,
            egui::Stroke::new(1.0, border),
            egui::StrokeKind::Inside,
        );
        text(
            p,
            tr.left() + 12.0,
            tr.top() + 10.0,
            if is_error { "✕" } else { "ⓘ" },
            13.0,
            if is_error {
                egui::Color32::from_rgb(0xC0, 0x20, 0x20)
            } else {
                egui::Color32::BLACK
            },
        );
        text(p, tr.left() + 44.0, tr.top() + 12.0, &line1, 13.0, egui::Color32::BLACK);
        text(
            p,
            tr.left() + 44.0,
            tr.top() + 12.0 + 18.0,
            &ellipsize(&line2, 34),
            13.0,
            egui::Color32::from_rgb(0x1A, 0x64, 0xC8),
        );
    }

    pub(super) fn handle_project_keys(&mut self, ctx: &egui::Context, now: f64) {
        // The module editor is a floating window with its own egui text input:
        // while it is open the configurator shortcuts must not steal keys.
        if self.module_window_open {
            return;
        }
        // The storage settings window owns the keyboard while open.
        if settings_window::is_open() {
            return;
        }
        // Query console / debugger text fields own the keyboard while focused.
        if Self::devtools_text_focused(ctx) {
            return;
        }
        // Delete confirmation and the «Действия» menu are modal: Esc closes
        // them, all other keys are ignored (clicks are the primary way).
        if self.designer_delete.is_some() {
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.designer_delete = None;
            }
            return;
        }
        if self.designer_actions_menu {
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.designer_actions_menu = false;
            }
            return;
        }
        // Apply confirmation is modal: Esc = Отмена (the click buttons are the
        // primary way; this matches the path prompt, unlike the live-tested
        // close confirmation that ignores Esc).
        if self.apply_confirm {
            let esc = ctx.input(|i| i.key_pressed(egui::Key::Escape));
            if esc {
                self.apply_confirm = false;
            }
            return;
        }
        // Object-editor «Действия» menu is modal for the keyboard: Esc closes.
        if self.editor_actions_menu {
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.editor_actions_menu = false;
            }
            return;
        }
        // Inline field of the object-editor window: typing edits its buffer,
        // Enter (Ctrl+Enter for «Пояснение») commits into the project model,
        // Esc cancels, Ctrl+S commits and saves the project.
        if self.editor_focus.is_some() && self.path_dialog.is_none() {
            let multiline = matches!(
                self.editor_focus,
                Some(EditorFocus::Main(ref k)) if k == "explanation"
            );
            let mut ops: Vec<EdKeyOp> = Vec::new();
            let mut esc = false;
            let mut enter = false;
            let mut save = false;
            ctx.input(|i| {
                for ev in &i.events {
                    match ev {
                        egui::Event::Text(t) => {
                            let s: String = if multiline {
                                t.replace("\r\n", "\n")
                                    .replace('\r', "\n")
                                    .chars()
                                    .filter(|c| *c == '\n' || !c.is_control())
                                    .collect()
                            } else {
                                t.chars().filter(|c| !c.is_control()).collect()
                            };
                            if !s.is_empty() {
                                ops.push(EdKeyOp::Text(s));
                            }
                        }
                        egui::Event::Paste(t) => {
                            let s: String = if multiline {
                                t.replace("\r\n", "\n")
                                    .replace('\r', "\n")
                                    .chars()
                                    .filter(|c| *c == '\n' || !c.is_control())
                                    .collect()
                            } else {
                                t.chars().filter(|c| !c.is_control()).collect()
                            };
                            if !s.is_empty() {
                                ops.push(EdKeyOp::Paste(s));
                            }
                        }
                        egui::Event::Key {
                            key,
                            pressed: true,
                            modifiers,
                            ..
                        } => match key {
                            egui::Key::Backspace => ops.push(EdKeyOp::Backspace),
                            egui::Key::Delete => ops.push(EdKeyOp::Delete),
                            egui::Key::Enter => {
                                if multiline && !modifiers.command {
                                    ops.push(EdKeyOp::Newline);
                                } else {
                                    enter = true;
                                }
                            }
                            egui::Key::Escape => esc = true,
                            egui::Key::ArrowLeft => ops.push(EdKeyOp::Left(modifiers.shift)),
                            egui::Key::ArrowRight => ops.push(EdKeyOp::Right(modifiers.shift)),
                            egui::Key::Home => ops.push(EdKeyOp::Home(modifiers.shift)),
                            egui::Key::End => ops.push(EdKeyOp::End(modifiers.shift)),
                            egui::Key::A if modifiers.command => ops.push(EdKeyOp::SelectAll),
                            egui::Key::C if modifiers.command => ops.push(EdKeyOp::Copy),
                            egui::Key::X if modifiers.command => ops.push(EdKeyOp::Cut),
                            egui::Key::S if modifiers.command => save = true,
                            _ => {}
                        },
                        _ => {}
                    }
                }
            });
            if esc {
                self.editor_focus = None;
                self.editor_edit.clear();
                self.editor_orig.clear();
                self.editor_sel_anchor = None;
                self.editor_scroll_x = 0.0;
                return;
            }
            let mut chars: Vec<char> = self.editor_edit.chars().collect();
            let mut caret = self.editor_caret.min(chars.len());
            let mut anchor = self.editor_sel_anchor.map(|a| a.min(chars.len()));
            let mut changed = false;
            let mut copied: Option<String> = None;
            for op in ops {
                match op {
                    EdKeyOp::Text(s) | EdKeyOp::Paste(s) => {
                        ed_insert(&mut chars, &mut caret, &mut anchor, &s);
                        changed = true;
                    }
                    EdKeyOp::Backspace => {
                        if !ed_delete_selection(&mut chars, &mut caret, &mut anchor) && caret > 0 {
                            caret -= 1;
                            chars.remove(caret);
                        }
                        changed = true;
                    }
                    EdKeyOp::Delete => {
                        if !ed_delete_selection(&mut chars, &mut caret, &mut anchor)
                            && caret < chars.len()
                        {
                            chars.remove(caret);
                        }
                        changed = true;
                    }
                    EdKeyOp::Left(shift) => {
                        let old = caret;
                        if shift {
                            if caret > 0 {
                                caret -= 1;
                            }
                            anchor = Some(anchor.unwrap_or(old));
                            if anchor == Some(caret) {
                                anchor = None;
                            }
                        } else if let Some((a, _)) = ed_selection(caret, anchor) {
                            caret = a;
                            anchor = None;
                        } else {
                            if caret > 0 {
                                caret -= 1;
                            }
                            anchor = None;
                        }
                    }
                    EdKeyOp::Right(shift) => {
                        let old = caret;
                        if shift {
                            if caret < chars.len() {
                                caret += 1;
                            }
                            anchor = Some(anchor.unwrap_or(old));
                            if anchor == Some(caret) {
                                anchor = None;
                            }
                        } else if let Some((_, b)) = ed_selection(caret, anchor) {
                            caret = b;
                            anchor = None;
                        } else {
                            if caret < chars.len() {
                                caret += 1;
                            }
                            anchor = None;
                        }
                    }
                    EdKeyOp::Home(shift) => {
                        let old = caret;
                        caret = 0;
                        if shift {
                            anchor = Some(anchor.unwrap_or(old));
                            if anchor == Some(caret) {
                                anchor = None;
                            }
                        } else {
                            anchor = None;
                        }
                    }
                    EdKeyOp::End(shift) => {
                        let old = caret;
                        caret = chars.len();
                        if shift {
                            anchor = Some(anchor.unwrap_or(old));
                            if anchor == Some(caret) {
                                anchor = None;
                            }
                        } else {
                            anchor = None;
                        }
                    }
                    EdKeyOp::SelectAll => {
                        anchor = if chars.is_empty() { None } else { Some(0) };
                        caret = chars.len();
                    }
                    EdKeyOp::Copy => {
                        if let Some((a, b)) = ed_selection(caret, anchor) {
                            copied = Some(chars[a..b].iter().collect());
                        }
                    }
                    EdKeyOp::Cut => {
                        if let Some((a, b)) = ed_selection(caret, anchor) {
                            copied = Some(chars[a..b].iter().collect());
                            chars.drain(a..b);
                            caret = a;
                            anchor = None;
                            changed = true;
                        }
                    }
                    EdKeyOp::Newline => {
                        ed_insert(&mut chars, &mut caret, &mut anchor, "\n");
                        changed = true;
                    }
                }
            }
            if let Some(text) = copied {
                ctx.copy_text(text);
            }
            if changed {
                self.editor_edit = chars.into_iter().collect();
            }
            self.editor_caret = caret;
            self.editor_sel_anchor = anchor;
            if enter {
                let _ = self.commit_editor_focus(now);
            } else if save && self.commit_editor_focus(now) {
                self.do_file_action(FileAction::Save, now);
            }
            return;
        }
        // Search box of the configurator (toolbar combo / tree panel field) is
        // an ordinary editable field: typing filters the tree live.
        if self.designer_search_focus && self.designer_focus.is_none() && self.path_dialog.is_none() {
            let mut typed = String::new();
            let mut backs = 0usize;
            let mut esc = false;
            let mut enter = false;
            let mut save = false;
            ctx.input(|i| {
                for ev in &i.events {
                    match ev {
                        egui::Event::Text(t) => typed.push_str(t),
                        egui::Event::Paste(t) => typed.push_str(t),
                        egui::Event::Key { key: egui::Key::Backspace, pressed: true, .. } => backs += 1,
                        egui::Event::Key { key: egui::Key::Escape, pressed: true, .. } => esc = true,
                        egui::Event::Key { key: egui::Key::Enter, pressed: true, .. } => enter = true,
                        egui::Event::Key { key: egui::Key::S, pressed: true, modifiers, .. } if modifiers.command => save = true,
                        _ => {}
                    }
                }
            });
            if esc {
                if self.designer_search.is_empty() {
                    self.designer_search_focus = false;
                } else {
                    self.designer_search.clear();
                }
            } else {
                for ch in typed.chars().filter(|c| !c.is_control()) {
                    self.designer_search.push(ch);
                }
                for _ in 0..backs {
                    self.designer_search.pop();
                }
                if enter {
                    self.find_next_in_tree(true, now);
                }
                if save {
                    self.designer_search_focus = false;
                    self.do_file_action(FileAction::Save, now);
                }
            }
            return;
        }
        let dialog_open = self.path_dialog.is_some();
        let focused = if dialog_open {
            None
        } else {
            self.designer_focus.clone()
        };
        let editing = focused.is_some();
        let module_focus = focused.map(|(_, f)| f.is_module()).unwrap_or(false);
        let mut typed = String::new();
        let mut edit_typed = String::new();
        let mut backspaces = 0usize;
        let mut edit_backspaces = 0usize;
        let mut clear = false;
        let mut edit_clear = false;
        let mut commit = false;
        let mut edit_commit = false;
        let mut edit_newline = false;
        let mut edit_cancel = false;
        let mut cancel = false;
        let mut new = false;
        let mut open = false;
        let mut save = false;
        let mut find_key = false;
        let mut undo_key = false;
        let mut redo_key = false;
        let mut run_enterprise = false;
        let mut help_key = false;
        let mut open_selected = false;
        let mut focus_search = false;
        ctx.input(|i| {
            for ev in &i.events {
                match ev {
                    egui::Event::Text(t) if dialog_open => typed.push_str(t),
                    egui::Event::Text(t) if editing => edit_typed.push_str(t),
                    egui::Event::Paste(t) if editing => edit_typed.push_str(t),
                    egui::Event::Key {
                        key: egui::Key::Backspace,
                        pressed: true,
                        ..
                    } if dialog_open => backspaces += 1,
                    egui::Event::Key {
                        key: egui::Key::Backspace,
                        pressed: true,
                        ..
                    } if editing => edit_backspaces += 1,
                    egui::Event::Key {
                        key: egui::Key::A,
                        pressed: true,
                        modifiers,
                        ..
                    } if dialog_open && modifiers.command => clear = true,
                    egui::Event::Key {
                        key: egui::Key::A,
                        pressed: true,
                        modifiers,
                        ..
                    } if editing && modifiers.command => edit_clear = true,
                    egui::Event::Key {
                        key: egui::Key::Enter,
                        pressed: true,
                        ..
                    } if dialog_open => commit = true,
                    egui::Event::Key {
                        key: egui::Key::Enter,
                        pressed: true,
                        modifiers,
                        ..
                    } if editing => {
                        if module_focus && !modifiers.command {
                            edit_newline = true;
                        } else {
                            edit_commit = true;
                        }
                    }
                    egui::Event::Key {
                        key: egui::Key::Enter,
                        pressed: true,
                        ..
                    } if !editing && !dialog_open => open_selected = true,
                    egui::Event::Key {
                        key: egui::Key::Escape,
                        pressed: true,
                        ..
                    } => {
                        if editing {
                            edit_cancel = true;
                        } else {
                            cancel = true;
                        }
                    }
                    egui::Event::Key {
                        key: egui::Key::F5,
                        pressed: true,
                        ..
                    } if !editing && !dialog_open => run_enterprise = true,
                    egui::Event::Key {
                        key: egui::Key::F1,
                        pressed: true,
                        ..
                    } => help_key = true,
                    // Ctrl+Alt+M — focus the configuration tree search box
                    // (advertised by the panel search hint and in F1 help).
                    egui::Event::Key {
                        key: egui::Key::M,
                        pressed: true,
                        modifiers,
                        ..
                    } if (modifiers.ctrl || modifiers.command)
                        && modifiers.alt
                        && !editing
                        && !dialog_open =>
                    {
                        focus_search = true;
                    }
                    egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } if modifiers.command => match key {
                        egui::Key::S => save = true,
                        egui::Key::N if !editing => new = true,
                        egui::Key::O if !editing => open = true,
                        egui::Key::F => find_key = true,
                        egui::Key::Z if !editing => undo_key = true,
                        egui::Key::Y if !editing => redo_key = true,
                        _ => {}
                    },
                    _ => {}
                }
            }
        });
        if dialog_open {
            if let Some(dialog) = &mut self.path_dialog {
                if clear {
                    dialog.text.clear();
                }
                dialog.text.push_str(&typed);
                for _ in 0..backspaces {
                    dialog.text.pop();
                }
                if !typed.is_empty() || backspaces > 0 || clear {
                    dialog.error = None;
                }
            }
            if cancel {
                self.path_dialog = None;
            } else if commit {
                self.commit_path_dialog(now);
            }
        } else if editing {
            if edit_clear {
                self.designer_edit.clear();
            }
            let filtered: String = if module_focus {
                edit_typed
            } else {
                edit_typed.chars().filter(|c| !c.is_control()).collect()
            };
            self.designer_edit.push_str(&filtered);
            for _ in 0..edit_backspaces {
                self.designer_edit.pop();
            }
            if edit_newline {
                self.designer_edit.push('\n');
            }
            if edit_cancel {
                self.designer_focus = None;
                self.designer_edit.clear();
            } else if edit_commit {
                let _ = self.try_commit_focus(now);
            } else if save && self.try_commit_focus(now) {
                self.do_file_action(FileAction::Save, now);
            }
        } else {
            if cancel {
                self.file_menu_open = false;
                self.designer_menu = None;
            }
            if find_key {
                self.designer_search_focus = true;
            }
            if focus_search {
                if !self.config_open {
                    self.config_open = true;
                    self.ensure_project();
                    self.designer_expanded.insert("root".into());
                    self.tree_cache_sig = 0;
                }
                self.designer_search_focus = true;
                self.designer_focus = None;
                self.designer_edit.clear();
            }
            if undo_key {
                self.undo_model(now);
            }
            if redo_key {
                self.redo_model(now);
            }
            if new {
                self.do_file_action(FileAction::New, now);
            }
            if open {
                self.open_path_dialog(DialogAction::Open);
            }
            if save {
                self.do_file_action(FileAction::Save, now);
            }
            if help_key {
                self.designer_help = true;
            }
            if open_selected {
                let key = self.designer_sel.clone();
                if key != "root" && !key.starts_with("folder:") {
                    if key.starts_with("obj:") {
                        self.clear_object_editor_minimized(ctx);
                    }
                    self.open_editor_for_key(&key);
                }
            }
            if run_enterprise && self.path_dialog.is_none() && self.designer_delete.is_none() {
                self.launch_enterprise(now);
            }
        }
    }

}
