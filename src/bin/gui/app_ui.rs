use super::*;

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let rect = ui.max_rect();
        let ctx = ui.ctx().clone();
        if self.loading.is_some() || self.load_error.is_some() {
            let pointer = ctx.input(|i| i.pointer.latest_pos());
            handle_window_chrome(&ctx, rect, pointer, false, true);
            self.draw_loading(ui, &ctx);
            return;
        }
        ui.painter().rect_filled(rect, 0.0, egui::Color32::WHITE);
        let p = ui.painter().clone();
        let x = rect.left();
        let y = rect.top();
        let w = rect.width();
        // Storage settings window: global Ctrl+Shift+M shortcut, Esc closes.
        if settings_window::shortcut_pressed(&ctx) {
            settings_window::toggle();
        }
        if settings_window::is_open() && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            settings_window::close();
        }
        let settings_open = settings_window::is_open();
        // F2 belongs to the active enterprise screen (edit item / cell / list
        // action); the global query constructor only handles F2 when no
        // enterprise screen is open (or in the configurator).
        if !settings_open
            && ctx.input(|i| i.key_pressed(egui::Key::F2))
            && self.f2_opens_query_constructor()
            && !report_ui::is_open()
        {
            self.query_window_open = !self.query_window_open;
        }
        if !settings_open && ctx.input(|i| i.key_pressed(egui::Key::F3)) {
            self.debug_window_open = !self.debug_window_open;
        }
        if !settings_open && ctx.input(|i| i.key_pressed(egui::Key::F4)) {
            self.messages_window_open = !self.messages_window_open;
        }
        // "Еще" menu is a modal overlay: while open, underlying clicks are
        // suppressed and the wheel scrolls the menu content instead.
        let menu_open = self.menu.is_some();
        let overlay_open = menu_open
            || self.doc_filter_menu
            || report_ui::is_open()
            || settings_window::is_open()
            || enterprise::choice_dialog_is_open()
            || (self.enterprise_shell.is_none() && enterprise::legacy_search_is_active());
        // The designer owns its keys (project menu / path prompt).
        if !self.mode_designer && !settings_open {
            self.handle_keys(&ctx, ui.ctx().input(|i| i.time));
        }
        let pointer = ctx.input(|i| i.pointer.latest_pos());
        let clicked_raw = ctx.input(|i| i.pointer.primary_clicked());
        let now = ui.ctx().input(|i| i.time);
        // Borderless window chrome: resize from edges/corners and move by the
        // painted title bar on pointer press (a drag cancels `clicked`, so
        // doing this on click never moved the window before).
        handle_window_chrome(&ctx, rect, pointer, self.mode_designer, self.loading.is_some() || self.load_error.is_some());
        // Internal splitter of the configuration panel: drag the right edge
        // of the tree panel to resize it (1C resizable configuration panel).
        if self.mode_designer && self.config_open {
            let edge_x = x + self.config_panel_w + 2.0;
            let in_y = pointer
                .map(|pt| pt.y >= y + 98.0 && pt.y < rect.bottom() - designer_skin::STATUS_H)
                .unwrap_or(false);
            let near_edge = pointer
                .map(|pt| (pt.x - edge_x).abs() <= 4.0)
                .unwrap_or(false);
            let primary_down = ctx.input(|i| i.pointer.primary_down());
            let primary_pressed = ctx.input(|i| i.pointer.primary_pressed());
            if self.panel_resize_anchor.is_none() && near_edge && in_y && primary_pressed {
                self.panel_resize_anchor =
                    Some(pointer.map(|pt| pt.x).unwrap_or(edge_x) - self.config_panel_w);
            }
            if let Some(anchor) = self.panel_resize_anchor {
                if primary_down {
                    if let Some(pt) = pointer {
                        self.config_panel_w =
                            (pt.x - x - anchor).clamp(190.0, (w * 0.6).max(260.0));
                    }
                    ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                } else {
                    self.panel_resize_anchor = None;
                }
            } else if near_edge && in_y {
                ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            }
        }
        let over_splitter = self.mode_designer
            && self.config_open
            && pointer
                .map(|pt| {
                    pt.y >= y + 98.0
                        && pt.y < rect.bottom() - designer_skin::STATUS_H
                        && (pt.x - (x + self.config_panel_w + 2.0)).abs() <= 4.0
                })
                .unwrap_or(false);
        self.maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        if let Some((line1, line2)) = self.save_notice.take() {
            self.toast_lines = Some((line1, line2, now));
        }
        let dbl_clicked = ctx.input(|i| i.pointer.button_double_clicked(egui::PointerButton::Primary));
        if menu_open {
            if let (Some(k), Some(pt)) = (self.menu, pointer) {
                let entries = menu_entries(k);
                let mr = menu_rect(k, egui::pos2(rect.left(), rect.top()), rect.width(), rect.height(), menu_content_h(entries));
                if mr.contains(pt) {
                    let dy = ctx.input(|i| i.smooth_scroll_delta.y);
                    if dy != 0.0 {
                        self.menu_scroll -= dy;
                    }
                }
            }
        }
        let mut clicked =
            clicked_raw && !overlay_open && !over_splitter && self.panel_resize_anchor.is_none();
        // Calendar popup is modal for clicks: an outside click only closes it.
        // While the year list is open it also covers its (taller) floating rect.
        if self.calendar_open && clicked {
            if let Some(pt) = pointer {
                let cal = calendar_rect(egui::pos2(x, y));
                let modal = if self.cal_year_list {
                    cal.union(year_list_rect(cal).expand(3.0))
                } else {
                    cal
                };
                if !modal.contains(pt) {
                    self.calendar_open = false;
                    self.cal_year_list = false;
                    clicked = false;
                }
            }
        }

        self.draw_query_constructor(&ctx);
        self.draw_debug_window(&ctx);
        self.draw_messages_window(&ctx);
        self.draw_module_window(&ctx, now);
        report_ui::draw(&ctx);
        let cache_base = self
            .session
            .source_base()
            .map(Path::to_path_buf)
            .or_else(|| self.source_path.as_ref().map(PathBuf::from));
        settings_window::draw(&ctx, cache_base.as_deref());
        self.draw_choice_dialog(&ctx, now);
        if self.mode_designer {
            self.draw_designer(&p, rect, &ctx, pointer, clicked, now);
            return;
        }

        let mut handled = false;
        if self.enterprise_shell.is_some() {
            self.draw_enterprise_shell(&p, rect, &ctx, pointer, clicked, dbl_clicked, now);
        } else {
        // title bar
        p.rect_filled(
            egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, TITLE_H)),
            0.0,
            TITLE_FILL,
        );
        p.line_segment(
            [egui::pos2(x, y + TITLE_H), egui::pos2(x + w, y + TITLE_H)],
            egui::Stroke::new(1.0, TITLE_BORDER),
        );
        let kind_name = self.session.kind().to_string();
        let caption = if kind_name.is_empty() {
            "remove-1c".to_string()
        } else {
            format!(
                "{} — remove-1c",
                self.session.title()
            )
        };
        text(&p, x + 92.0, y + 7.0, &caption, 14.0, egui::Color32::BLACK);
        // main search box (title bar): right edge at x+w-237, width 298, y+4, h=22
        // (measured live 1920x1080: x=1385..1683, y=4..26)
        let title_search = enterprise::legacy_title_search_rect(egui::pos2(x, y), w);
        enterprise::draw_legacy_title_search(&p, title_search);
        // right-side title icons between search box and window buttons:
        // bell, history/clock, star, hamburger (ends at x+w-115, before w-84)
        for (i, glyph) in ["◔", "↺", "☆", "☰"].iter().enumerate() {
            text(&p, x + w - 237.0 + (i as f32) * 34.0, y + 7.0, glyph, 14.0, egui::Color32::BLACK);
        }
        // custom window buttons (borderless mode): min / max / close at right edge of title bar
        let btn_min = egui::Rect::from_min_size(egui::pos2(x + w - 84.0, y), egui::vec2(28.0, TITLE_H));
        let btn_max = egui::Rect::from_min_size(egui::pos2(x + w - 56.0, y), egui::vec2(28.0, TITLE_H));
        let btn_close = egui::Rect::from_min_size(egui::pos2(x + w - 28.0, y), egui::vec2(28.0, TITLE_H));
        for (r, g) in [(&btn_min, "−"), (&btn_max, "□"), (&btn_close, "✕")] {
            p.text(r.center(), egui::Align2::CENTER_CENTER, g, egui::FontId::proportional(14.0), egui::Color32::BLACK);
        }
        let mut title_handled = false;
        if clicked {
            if let Some(pos) = pointer {
                if btn_close.contains(pos) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    title_handled = true;
                } else if btn_max.contains(pos) {
                    self.maximized = !self.maximized;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(self.maximized));
                    title_handled = true;
                } else if btn_min.contains(pos) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                    title_handled = true;
                } else if title_search.contains(pos) {
                    self.begin_legacy_search();
                    title_handled = true;
                }
            }
        }

        // sections band
        p.rect_filled(
            egui::Rect::from_min_size(egui::pos2(x, y + TITLE_H), egui::vec2(w, SECTIONS_H)),
            0.0,
            TITLE_FILL,
        );
        let tab0 = egui::Rect::from_min_size(egui::pos2(x, y + TITLE_H), egui::vec2(142.0, SECTIONS_H));
        let tab1 =
            egui::Rect::from_min_size(egui::pos2(x + 142.0, y + TITLE_H), egui::vec2(137.0, SECTIONS_H));
        if self.session.sel_tab == 0 {
            p.rect_filled(tab0, 0.0, BAND_FILL);
        }
        if self.session.sel_tab == 1 {
            p.rect_filled(tab1, 0.0, BAND_FILL);
        }
        p.line_segment(
            [egui::pos2(x, y + TITLE_H + SECTIONS_H - 1.0), egui::pos2(x + w, y + TITLE_H + SECTIONS_H - 1.0)],
            egui::Stroke::new(1.0, SECT_BORDER),
        );
        text(&p, x + 72.0, y + TITLE_H + 26.0, "Главное", 14.0, egui::Color32::BLACK);
        if self.session.sel_tab == 0 {
            p.line_segment(
                [egui::pos2(x + 72.0, y + TITLE_H + 44.0), egui::pos2(x + 124.0, y + TITLE_H + 44.0)],
                egui::Stroke::new(1.0, egui::Color32::BLACK),
            );
        }
        p.circle_filled(
            egui::pos2(x + 142.0 + 28.0, y + TITLE_H + 34.0),
            12.0,
            egui::Color32::from_rgb(0xFF, 0xC7, 0x33),
        );
        text(&p, x + 142.0 + 62.0, y + TITLE_H + 26.0, "Основная", 14.0, egui::Color32::BLACK);
        if self.session.sel_tab == 1 {
            p.line_segment(
                [egui::pos2(x + 204.0, y + TITLE_H + 44.0), egui::pos2(x + 262.0, y + TITLE_H + 44.0)],
                egui::Stroke::new(1.0, egui::Color32::BLACK),
            );
        }

        // command band
        let band_y = y + TITLE_H + SECTIONS_H;
        p.rect_filled(
            egui::Rect::from_min_size(egui::pos2(x, band_y), egui::vec2(w, BAND_H)),
            0.0,
            BAND_FILL,
        );
        p.line_segment(
            [egui::pos2(x, band_y + BAND_H - 2.0), egui::pos2(x + w, band_y + BAND_H - 2.0)],
            egui::Stroke::new(1.0, egui::Color32::from_gray(160)),
        );
        // command links of the running configuration, measured like the demo
        // band (start x=18, 24px gap); same geometry, colours and 14px font.
        // The visible links are cached by command-list revision and band
        // geometry; only the links that fit are measured on invalidation and
        // no command is cloned into the hit list (indices point into
        // `enterprise_commands`).
        let mut command_rects: Vec<(egui::Rect, EnterpriseCommand)> = Vec::new();
        if self.session.sel_tab == 1 {
            let font = egui::FontId::proportional(14.0);
            let rev = self.enterprise_commands_rev;
            let x_bits = x;
            let commands = &self.enterprise_commands;
            let cache = &mut self.command_band_cache;
            let visible = cache.layout(rev, commands, 0.0, 0.0, w, |title| {
                // Positions are baked relative to (0, 0) and shifted below,
                // so moving the window does not re-measure the links or
                // invalidate the cache.
                p.layout_no_wrap(title.to_string(), font.clone(), egui::Color32::BLACK)
                    .size()
                    .x
            });
            for (rect, idx) in visible.iter() {
                if let Some(cmd) = commands.get(*idx) {
                    let lx = x_bits + rect.left();
                    text(&p, lx, band_y + 16.0, &cmd.title, 14.0, egui::Color32::BLACK);
                    command_rects.push((
                        egui::Rect::from_min_size(
                            egui::pos2(lx, band_y + 16.0),
                            egui::vec2(rect.width(), 22.0),
                        ),
                        cmd.clone(),
                    ));
                }
            }
        }

        // «Главное» start page: clicked links open the same lists as the band.
        let show_home = self.session.sel_tab == 0
            && self.register_list.is_none()
            && self.session.item.is_none()
            && self.current_list_object().is_none();
        let mut home_links: Vec<(egui::Rect, EnterpriseCommand)> = Vec::new();
        if show_home {
            home_links = self.draw_home_page(&p, x, y, w, rect.bottom());
        }

        // clicks: tabs + band links (before forms, which handle their own clicks)
        handled = title_handled;
        if clicked {
            if let Some(pos) = pointer {
                if tab0.contains(pos) {
                    self.session.go_home();
                    self.register_list = None;
                    self.list_scroll = 0.0;
                    self.editing = false;
                    self.picker_open = false;
                    self.close_confirm = false;
                    self.doc_dirty = false;
                    self.field_focus = 0;
                    self.field_buf.clear();
                    self.calendar_open = false;
                    handled = true;
                } else if tab1.contains(pos) {
                    self.session.sel_tab = 1;
                    handled = true;
                } else if self.session.sel_tab == 1 {
                    if let Some(cmd) = command_at(&command_rects, pos) {
                        let cmd = cmd.clone();
                        self.open_enterprise_object(&cmd);
                        handled = true;
                    }
                } else if self.session.sel_tab == 0 {
                    if let Some(cmd) = command_at(&home_links, pos) {
                        let cmd = cmd.clone();
                        self.open_enterprise_object(&cmd);
                        handled = true;
                    }
                }
            }
        }

        // content form: an open register list wins, then an item form, then the
        // forms runtime list screens (registers are read-only).
        self.draw_enterprise_screens(
            &p,
            egui::pos2(x, y),
            w,
            rect.bottom(),
            pointer,
            clicked && !handled,
            dbl_clicked,
            now,
        );
        }

        if self.pickall_open {
            self.draw_pickall(&p, egui::pos2(x, y), w, rect.height(), pointer, clicked && !handled);
        }
        if self.enterprise_shell.is_none() {
            self.draw_legacy_search_popup(
                &p,
                egui::pos2(x, y),
                w,
                pointer,
                clicked_raw
                    && self.menu.is_none()
                    && !self.doc_filter_menu
                    && !report_ui::is_open()
                    && !enterprise::choice_dialog_is_open(),
                now,
            );
        }
        if self.del_confirm {
            self.draw_delete_confirm(&p, egui::pos2(x, y), w, rect.height(), pointer, clicked && !handled, now);
        }
        if self.close_confirm {
            self.draw_close_confirm(&p, egui::pos2(x, y), w, rect.height(), pointer, clicked && !handled, now);
        }

        // transient toast (C# clone Enterprise.cs): white 290x76 at right-300/bottom-92,
        // border #FFC733, "ⓘ" glyph, first line black, second line blue #1A64C8, expires after 4s
        self.draw_toast(&p, egui::pos2(x, y), w, rect.bottom(), now, &ctx);

        // "Еще" dropdown menu: topmost modal overlay (above forms and dialogs)
        if menu_open {
            if self.enterprise_shell.is_some() {
                let content_base = egui::pos2(
                    x + enterprise_shell::ENT_PANEL_W,
                    y + enterprise_shell::ENT_TITLE_H - CONTENT_Y,
                );
                let content_w = (w - enterprise_shell::ENT_PANEL_W).max(0.0);
                let menu_h = rect.height() + CONTENT_Y - enterprise_shell::ENT_TITLE_H;
                self.draw_menu(&p, content_base, content_w, menu_h, pointer, clicked_raw, now);
            } else {
                self.draw_menu(&p, egui::pos2(x, y), w, rect.height(), pointer, clicked_raw, now);
            }
        }
        // docList filter dropdown: same modal overlay layer
        if self.doc_filter_menu {
            if self.enterprise_shell.is_some() {
                self.draw_filter_menu(
                    &p,
                    egui::pos2(x, y + enterprise_shell::ENT_TITLE_H - CONTENT_Y),
                    w,
                    pointer,
                    clicked_raw,
                );
            } else {
                self.draw_filter_menu(&p, egui::pos2(x, y), w, pointer, clicked_raw);
            }
        }
    }
}

impl App {
    /// Draw the open enterprise screen (register list, item form or list form)
    /// inside the given content area. `base` is the legacy shell origin: the
    /// screens draw at `base.y + CONTENT_Y`, so the data-driven shell passes
    /// `content_top - CONTENT_Y` to place them under its title bar.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_enterprise_screens(
        &mut self,
        p: &egui::Painter,
        base: egui::Pos2,
        w: f32,
        bottom: f32,
        pointer: Option<egui::Pos2>,
        clicked: bool,
        dbl_clicked: bool,
        now: f64,
    ) {
        if self.register_list.is_some() {
            self.draw_register_list(p, base, w, bottom, pointer, clicked, now);
        } else if self.session.item.is_some() {
            match self.session.kind().to_string().as_str() {
                "docItem" => {
                    if self.is_demo_item(ObjectKind::Document) {
                        self.draw_doc_item(
                            p,
                            base,
                            w,
                            pointer,
                            clicked && !self.close_confirm,
                            dbl_clicked,
                            now,
                        )
                    } else {
                        self.draw_generic_item(p, base, w, pointer, clicked, now)
                    }
                }
                "catalogItem" => {
                    if self.is_demo_item(ObjectKind::Catalog) {
                        self.draw_catalog_item(p, base, w, pointer, clicked, now)
                    } else {
                        self.draw_generic_item(p, base, w, pointer, clicked, now)
                    }
                }
                _ => {}
            }
        } else if let Some((_, list_kind)) = self.current_list_object() {
            match list_screen(&list_kind) {
                ListScreen::Documents => {
                    self.draw_doc_list(p, base, w, bottom, pointer, clicked, dbl_clicked, now)
                }
                ListScreen::Catalogs => {
                    self.draw_catalog_list(p, base, w, bottom, pointer, clicked, dbl_clicked, now)
                }
                ListScreen::Registers => {}
            }
        }
    }
}
