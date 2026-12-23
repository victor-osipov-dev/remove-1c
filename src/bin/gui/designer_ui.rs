use super::*;

impl App {
    pub(super) fn draw_designer(&mut self, p: &egui::Painter, rect: egui::Rect, ctx: &egui::Context, pointer: Option<egui::Pos2>, clicked: bool, now: f64) {
        // Configurator shell: real 1C 8.3 look, measured on the VM capture
        // (see ui::designer_skin for geometry, colours and the real icon atlas).
        let x = rect.left();
        let y = rect.top();
        let w = rect.width();
        let bottom = rect.bottom();
        let client_bottom = bottom - designer_skin::STATUS_H;

        // Project state: lazily built from the session configuration, then
        // driven by the «Файл» menu (no native file dialog, see path_dialog).
        self.ensure_project();

        // Developer tools (query console F6, module debugger F3): painted as
        // egui windows; clicks over them must not fall through to the custom
        // painted shell below.
        self.handle_designer_devtools(ctx);
        let clicked = clicked
            && pointer
                .map(|pt| !Self::devtools_pointer_captured(ctx, pt))
                .unwrap_or(true);
        self.handle_project_keys(ctx, now);
        // Interactive panel state kept in egui temp memory (the App struct has
        // no dedicated fields): the pin toggles the «pinned» panel state and
        // is highlighted + announced with a hint/status message.
        let panel_pinned = designer_panel_pinned(ctx);
        let modal_overlay = self.support_dialog_open
            || self.designer_help
            || self.designer_about
            || settings_window::is_open()
            || self.designer_delete.is_some()
            || self.designer_actions_menu
            || self.apply_confirm
            || self.path_dialog.is_some()
            || self.file_menu_open
            || self.designer_menu.is_some();

        let project_title = self
            .project
            .as_ref()
            .map(|project| project.title())
            .unwrap_or_default();
        let caption = format!("remove-1c — конфигуратор — {}", project_title);
        designer_skin::draw_title(ctx, p, x, y, w, &caption);
        // Keep the OS window title in sync (it also carries the dirty marker).
        let window_title = format!("remove-1c — конфигуратор — {}", project_title);
        if window_title != self.last_window_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(window_title.clone()));
            self.last_window_title = window_title;
        }
        let btn_min = egui::Rect::from_min_size(egui::pos2(x + w - 84.0, y), egui::vec2(28.0, 23.0));
        let btn_max = egui::Rect::from_min_size(egui::pos2(x + w - 56.0, y), egui::vec2(28.0, 23.0));
        let btn_close = egui::Rect::from_min_size(egui::pos2(x + w - 28.0, y), egui::vec2(28.0, 23.0));

        // cream band: menu bar y23-45 + toolbar rows y45-98
        p.rect_filled(
            egui::Rect::from_min_size(egui::pos2(x, y + designer_skin::MENU_Y), egui::vec2(w, 75.0)),
            0.0,
            designer_skin::CREAM,
        );
        let file_menu_btn = designer_skin::draw_menu(p, x, y, w, self.file_menu_open);
        if let Some(idx) = self.designer_menu {
            if idx < designer_skin::MENU_ITEMS.len() {
                let start = designer_skin::MENU_ITEMS[idx].1 - 7.0;
                let end = if idx + 1 < designer_skin::MENU_ITEMS.len() {
                    designer_skin::MENU_ITEMS[idx + 1].1 - 7.0
                } else {
                    start + 58.0
                };
                p.rect_filled(
                    egui::Rect::from_min_size(egui::pos2(x + start, y + 23.0), egui::vec2(end - start, 22.0)),
                    0.0,
                    SEL_FILL,
                );
                text(
                    p,
                    x + designer_skin::MENU_ITEMS[idx].1,
                    y + 26.5,
                    designer_skin::MENU_ITEMS[idx].0,
                    11.0,
                    egui::Color32::BLACK,
                );
            }
        }
        let hover_toolbar_clear = pointer
            .map(|pt| designer_skin::toolbar_search_clear_rect(x, y).contains(pt))
            .unwrap_or(false);
        designer_skin::draw_toolbar_state(ctx, p, x, y, hover_toolbar_clear);
        if !self.designer_search.is_empty() || self.designer_search_focus {
            let combo = egui::Rect::from_min_size(egui::pos2(x + 306.0, y + 50.0), egui::vec2(117.0, 17.0));
            p.rect_filled(combo, 0.0, egui::Color32::WHITE);
            let shown = ellipsize(&self.designer_search, 16);
            text(p, combo.left() + 3.0, combo.top() + 1.5, &shown, 12.0, egui::Color32::BLACK);
            if self.designer_search_focus {
                p.rect_stroke(
                    combo.expand(1.0),
                    egui::CornerRadius::same(1),
                    egui::Stroke::new(1.0, egui::Color32::from_rgb(0x2A, 0x7F, 0xD4)),
                    egui::StrokeKind::Inside,
                );
            }
        }

        // beige client area with dividers, then the left tree panel chrome
        let panel_w = self.config_panel_w;
        if self.config_open {
            designer_skin::draw_client_w(p, x, y, w, client_bottom, panel_w);
        } else {
            // Closed configuration: plain beige client without panel dividers.
            let client_h = (client_bottom - (y + 98.0)).max(0.0);
            p.rect_filled(
                egui::Rect::from_min_size(egui::pos2(x, y + 98.0), egui::vec2(w, client_h)),
                0.0,
                designer_skin::CLIENT_FILL,
            );
        }
        let mut hover_hint: Option<(&'static str, egui::Pos2)> = None;
        if self.config_open {
            let pin_rect = designer_skin::panel_pin_rect(x, y, panel_w);
            let close_rect = designer_skin::panel_close_rect(x, y, panel_w);
            let clear_rect = designer_skin::panel_search_clear_rect(x, y, panel_w);
            let hover_pin = pointer.map(|pt| pin_rect.contains(pt)).unwrap_or(false);
            let hover_close = pointer.map(|pt| close_rect.contains(pt)).unwrap_or(false);
            let hover_clear = pointer.map(|pt| clear_rect.contains(pt)).unwrap_or(false);
            let hover_action = pointer
                .and_then(|pt| designer_skin::panel_action_icon_at(pt, x, y, panel_w));
            designer_skin::draw_panel_chrome_state(
                ctx,
                p,
                x,
                y,
                client_bottom,
                panel_w,
                designer_skin::PanelChromeState {
                    pinned: panel_pinned,
                    hover_pin,
                    hover_close,
                    hover_clear,
                    actions_open: self.designer_actions_menu,
                    hover_action,
                },
            );
            if !self.designer_search.is_empty() || self.designer_search_focus {
                let sr = egui::Rect::from_min_size(
                    egui::pos2(x + 2.0, y + designer_skin::SEARCH_Y + 2.0),
                    egui::vec2((panel_w - 22.0).max(20.0), 15.0),
                );
                p.rect_filled(sr, 0.0, egui::Color32::WHITE);
                if self.designer_search.is_empty() {
                    text(
                        p,
                        sr.left() + 1.0,
                        sr.top() + 1.0,
                        "Поиск (Ctrl+Alt+M)",
                        10.4,
                        designer_skin::PLACEHOLDER,
                    );
                } else {
                    let shown = ellipsize(&self.designer_search, 30);
                    text(p, sr.left() + 3.0, sr.top() + 1.0, &shown, 11.0, egui::Color32::BLACK);
                }
            }
            if let Some(pt) = pointer {
                if pin_rect.contains(pt) {
                    hover_hint = Some((
                        if panel_pinned {
                            "Открепить панель"
                        } else {
                            "Закрепить панель"
                        },
                        pt,
                    ));
                } else if close_rect.contains(pt) {
                    hover_hint = Some(("Закрыть панель конфигурации", pt));
                } else if clear_rect.contains(pt) {
                    hover_hint = Some(("Очистить поиск", pt));
                } else if let Some(icon) = hover_action {
                    hover_hint = Some((icon.hint(), pt));
                }
            }
        } else {
            // Closed configuration: the toolbar shows the «Открыть конфигурацию»
            // button (second toolbar row, first icon) with a hint on hover.
            let btn = egui::Rect::from_min_size(egui::pos2(x + 6.0, y + 72.0), egui::vec2(25.0, 25.0));
            let hovered = pointer.map(|pt| btn.contains(pt)).unwrap_or(false);
            if hovered {
                p.rect_filled(btn, 0.0, egui::Color32::WHITE);
                p.rect_stroke(
                    btn,
                    egui::CornerRadius::same(2),
                    egui::Stroke::new(1.0, egui::Color32::from_rgb(0xB8, 0xB2, 0x92)),
                    egui::StrokeKind::Inside,
                );
            }
            designer_skin::sprite(ctx, p, designer_skin::Spr::TbOpen, x + 10.0, y + 76.0);
            if hovered {
                if let Some(pt) = pointer {
                    designer_skin::draw_hint_tooltip(
                        p,
                        pt,
                        "Открыть конфигурацию",
                        egui::Rect::from_min_max(egui::pos2(x, y), egui::pos2(x + w, bottom)),
                    );
                }
            }
        }

        // tree rows (clipped to the white list area inside the panel frame)
        let tree_top = y + designer_skin::TREE_ROWS_Y;
        let tree_h = (client_bottom - 1.0 - tree_top).max(0.0);
        let list_rect = egui::Rect::from_min_max(
            egui::pos2(x + 1.0, tree_top),
            egui::pos2(x + (panel_w - 17.0).max(40.0), client_bottom - 1.0),
        );
        let empty_rows: std::rc::Rc<Vec<DRow>> = std::rc::Rc::new(Vec::new());
        let rows_rc = if self.config_open {
            self.designer_rows_cached()
        } else {
            empty_rows
        };
        let rows: &[DRow] = rows_rc.as_slice();
        let content_h = rows.len() as f32 * designer_skin::TREE_ROW_H;
        let max_scroll = (content_h - tree_h).max(0.0);
        let mut tree_scrollbar: Option<designer_skin::TreeScrollbarGeom> = None;
        if self.config_open {
            if let Some(pt) = pointer {
                let over_panel = pt.x >= x && pt.x < x + panel_w && pt.y >= tree_top && pt.y < client_bottom;
                if over_panel {
                    let dy = ctx.input(|i| i.smooth_scroll_delta.y);
                    if dy != 0.0 {
                        self.designer_scroll -= dy;
                    }
                }
            }
            self.designer_scroll = self.designer_scroll.clamp(0.0, max_scroll);

            // Scrollbar thumb dragging: the press position and starting scroll
            // are stored in egui temp memory for the duration of the drag.
            let drag_id = egui::Id::new(TREE_SCROLL_DRAG_ID);
            let primary_down = ctx.input(|i| i.pointer.primary_down());
            let primary_pressed = ctx.input(|i| i.pointer.primary_pressed());
            let geom_before = designer_skin::tree_scrollbar_geom(
                x,
                y,
                client_bottom,
                panel_w,
                self.designer_scroll,
                max_scroll,
                content_h,
                tree_h,
            );
            if modal_overlay {
                ctx.data_mut(|d| d.remove::<DesignerScrollDrag>(drag_id));
            } else if let Some(drag) = ctx.data(|d| d.get_temp::<DesignerScrollDrag>(drag_id)) {
                if primary_down {
                    if let Some(pt) = pointer {
                        self.designer_scroll = Self::designer_scroll_from_drag(
                            drag.start_scroll,
                            drag.start_y,
                            pt.y,
                            max_scroll,
                            drag.thumb_travel,
                        );
                    }
                } else {
                    ctx.data_mut(|d| d.remove::<DesignerScrollDrag>(drag_id));
                }
            }
            if !modal_overlay
                && primary_pressed
                && geom_before.thumb_rect != egui::Rect::NOTHING
                && geom_before.thumb_travel > 0.0
            {
                if let Some(pt) = pointer {
                    if geom_before.thumb_rect.contains(pt) {
                        ctx.data_mut(|d| {
                            d.insert_temp(
                                drag_id,
                                DesignerScrollDrag {
                                    start_y: pt.y,
                                    start_scroll: self.designer_scroll,
                                    thumb_travel: geom_before.thumb_travel,
                                },
                            );
                        });
                    }
                }
            }
            self.designer_scroll = self.designer_scroll.clamp(0.0, max_scroll);
            let geom = designer_skin::tree_scrollbar_geom(
                x,
                y,
                client_bottom,
                panel_w,
                self.designer_scroll,
                max_scroll,
                content_h,
                tree_h,
            );
            tree_scrollbar = Some(geom);

            let tp = p.with_clip_rect(list_rect);
            let first_visible = ((self.designer_scroll / designer_skin::TREE_ROW_H).floor() as usize).min(rows.len());
            let support_text = support_state_hint(self.support_state);
            for (i, row) in rows.iter().enumerate().skip(first_visible) {
                let row_top = tree_top + (i as f32) * designer_skin::TREE_ROW_H - self.designer_scroll;
                if row_top + designer_skin::TREE_ROW_H < tree_top || row_top > client_bottom - 1.0 {
                    continue;
                }
                designer_skin::draw_tree_row(
                    ctx,
                    &tp,
                    x,
                    row_top,
                    row.level,
                    row.icon,
                    &row.label,
                    row.expandable,
                    row.expanded,
                    row.key == self.designer_sel,
                );
                // Supplier support icon at the right edge of the row.
                let icon_x = x + panel_w - 29.0;
                designer_skin::draw_support_icon(&tp, icon_x, row_top + 3.0, self.support_state);
                if let Some(pt) = pointer {
                    let r = egui::Rect::from_min_size(
                        egui::pos2(icon_x - 1.0, row_top + 1.0),
                        egui::vec2(12.0, 16.0),
                    );
                    if r.contains(pt) {
                        hover_hint = Some((support_text, pt));
                    }
                }
            }
            designer_skin::draw_tree_scrollbar_w(
                p,
                x,
                y,
                client_bottom,
                panel_w,
                self.designer_scroll,
                max_scroll,
                content_h,
                tree_h,
            );
        }
        if hover_toolbar_clear {
            if let Some(pt) = pointer {
                hover_hint = Some(("Очистить поиск", pt));
            }
        }

        // Workspace: the object-editing child window opens on double-click in
        // the configuration tree (real 1C MDI child). There is no persistent
        // properties panel and no non-original «Редактор объекта» button.
        let work_rect = egui::Rect::from_min_max(
            egui::pos2(x + panel_w + 4.0, y + 98.0),
            egui::pos2(x + w, client_bottom),
        );
        // status bar (hint + CAP / NUM / ru panes)
        designer_skin::draw_status_bar(p, x, w, client_bottom, bottom);
        let ed_hit = if self.editor_open {
            self.draw_object_editor(p, work_rect, ctx, pointer, now)
        } else {
            EditorHit::default()
        };
        if let Some((txt, pt)) = hover_hint {
            designer_skin::draw_hint_tooltip(
                p,
                pt,
                txt,
                egui::Rect::from_min_max(egui::pos2(x, y), egui::pos2(x + w, bottom)),
            );
        }

        // Project menu, path prompt and apply confirmation are topmost overlays.
        if self.file_menu_open {
            self.draw_designer_file_menu(p, x, y, pointer);
        }
        if let Some(idx) = self.designer_menu {
            self.draw_bar_menu(p, idx, x, y, pointer);
        }
        self.draw_path_dialog(p, x, y, w, bottom);
        if self.apply_confirm {
            self.draw_apply_confirm(p, x, y, w, bottom);
        }
        if self.designer_actions_menu {
            self.draw_designer_actions_menu(p, x, y, pointer);
        }
        if let Some((kind, name)) = &self.designer_delete {
            self.draw_designer_delete_confirm(p, x, y, w, bottom, kind, name);
        }
        if self.designer_help || self.designer_about {
            self.draw_designer_info_dialog(p, x, y, w, bottom);
        }
        if self.support_dialog_open {
            self.draw_support_dialog(p, x, y, w, bottom);
        }
        if self.support_recalc_until > now {
            let hint = "Обновление сведений о поддержке конфигурации...";
            p.rect_filled(
                egui::Rect::from_min_size(egui::pos2(x + 1.0, client_bottom + 1.0), egui::vec2(360.0, 15.0)),
                0.0,
                designer_skin::CREAM,
            );
            text(p, x + 8.0, client_bottom + 2.0, hint, 12.0, egui::Color32::from_rgb(0x20, 0x40, 0x80));
        }

        // Notice line in the status bar (saved/opened/error), 4 s.
        if let Some((message, at)) = self.project_notice.clone() {
            if now - at < 4.0 {
                text(p, x + 8.0, client_bottom + 2.0, &message, 12.0, egui::Color32::from_rgb(0x20, 0x40, 0x80));
            } else {
                self.project_notice = None;
            }
        }

        // Toast of the last apply (summary or nothing); also drawn in enterprise mode.
        self.draw_toast(p, egui::pos2(x, y), w, bottom, now, ctx);

        // interactions: overlays are modal; otherwise window buttons, tree rows
        // and the properties panel.
        if clicked {
            if let Some(pos) = pointer {
                if self.support_dialog_open {
                    let dlg = support_dialog_rect(x, y, w, bottom);
                    let (ok, cancel, help) = support_button_rects(dlg);
                    let mut chosen = None;
                    for group in 0..2usize {
                        for idx in 0..3usize {
                            if support_radio_rect(dlg, group, idx).contains(pos) {
                                chosen = Some((group, idx as u8));
                            }
                        }
                    }
                    if let Some((group, idx)) = chosen {
                        self.support_choice[group] = idx;
                    } else if ok.contains(pos) {
                        let next = self.support_choice[1];
                        let changed = next != self.support_state;
                        self.support_state = next;
                        self.support_dialog_open = false;
                        if changed {
                            self.support_recalc_until = now + 1.2;
                            self.project_notice = Some((
                                "Сведения о поддержке обновлены: правила применены ко всем объектам конфигурации"
                                    .to_string(),
                                now,
                            ));
                        }
                    } else if cancel.contains(pos) {
                        self.support_dialog_open = false;
                    } else if help.contains(pos) {
                        self.support_dialog_open = false;
                        self.designer_help = true;
                    } else if support_close_rect(dlg).contains(pos) || !dlg.contains(pos) {
                        self.support_dialog_open = false;
                    }
                } else if self.designer_help || self.designer_about {
                    let dlg = designer_info_rect(x, y, w, bottom);
                    let ok = egui::Rect::from_min_size(
                        egui::pos2(dlg.right() - 110.0, dlg.bottom() - 38.0),
                        egui::vec2(92.0, 26.0),
                    );
                    if ok.contains(pos) || !dlg.contains(pos) {
                        self.designer_help = false;
                        self.designer_about = false;
                    }
                } else if let Some((kind, name)) = self.designer_delete.clone() {
                    let r = apply_confirm_rects(egui::pos2(x, y), w, bottom - y);
                    if r.yes.contains(pos) {
                        self.designer_delete = None;
                        let before = self.project.as_ref().map(|p| p.model.clone());
                        self.clear_object_editor_minimized(ctx);
                        self.delete_designer_object(kind, name, now);
                        self.record_undo_snapshot(before);
                    } else if r.no.contains(pos) || r.cancel.contains(pos) {
                        self.designer_delete = None;
                    }
                } else if self.designer_actions_menu {
                    let menu_rect = designer_actions_menu_rect(x, y);
                    if let Some(action) = self.designer_action_at(pos, menu_rect) {
                        self.designer_actions_menu = false;
                        let before = self.project.as_ref().map(|p| p.model.clone());
                        self.run_designer_action(action, now);
                        self.record_undo_snapshot(before);
                    } else if !menu_rect.contains(pos) {
                        self.designer_actions_menu = false;
                    }
                } else if self.apply_confirm {
                    let lines =
                        apply_preview_lines(&self.apply_preview, self.apply_destructive_confirm);
                    let r = apply_confirm_rects_for_lines(
                        egui::pos2(x, y),
                        w,
                        bottom - y,
                        lines.len(),
                    );
                    if r.merge.contains(pos) {
                        if self.apply_mode != ApplyMode::Merge {
                            self.apply_mode = ApplyMode::Merge;
                            self.refresh_apply_preview();
                        }
                    } else if r.full.contains(pos) {
                        if self.apply_mode != ApplyMode::Full {
                            self.apply_mode = ApplyMode::Full;
                            self.refresh_apply_preview();
                        }
                    } else if r.yes.contains(pos) {
                        match apply_yes_action(&self.apply_preview, self.apply_destructive_confirm)
                        {
                            ApplyYes::Ignore => {}
                            ApplyYes::Arm => self.apply_destructive_confirm = true,
                            ApplyYes::Apply => {
                                self.apply_confirm = false;
                                self.apply_project_configuration(now);
                            }
                        }
                    } else if r.no.contains(pos) || r.cancel.contains(pos) {
                        self.apply_confirm = false;
                        self.apply_destructive_confirm = false;
                    }
                } else if self.path_dialog.is_some() {
                    let dialog_rect = path_dialog_rect(x, y, w, bottom);
                    if path_dialog_ok_rect(dialog_rect).contains(pos) {
                        self.commit_path_dialog(now);
                    } else if path_dialog_cancel_rect(dialog_rect).contains(pos) {
                        self.path_dialog = None;
                    }
                } else if self.file_menu_open {
                    let menu_rect = self.designer_file_menu_rect(x, y);
                    if let Some(action) = self.designer_file_row_at(pos, menu_rect) {
                        self.file_menu_open = false;
                        self.do_file_action(action, now);
                    } else {
                        // outside the rows (including the «Файл» label) closes
                        self.file_menu_open = false;
                    }
                } else if let Some(idx) = self.designer_menu {
                    let mrect = bar_menu_rect(idx, x, y);
                    if let Some(action) = bar_menu_action_at(idx, pos, mrect) {
                        self.designer_menu = None;
                        self.run_bar_action(action, now);
                    } else {
                        self.designer_menu = None;
                        if let Some(t) = menu_title_at(pos, x, y) {
                            if t == 0 {
                                self.file_menu_open = true;
                            } else {
                                self.designer_menu = Some(t);
                            }
                        }
                    }
                } else if let Some(mi) = menu_title_at(pos, x, y) {
                    self.file_menu_open = false;
                    self.designer_actions_menu = false;
                    if mi == 0 {
                        self.file_menu_open = true;
                    } else {
                        self.designer_menu = Some(mi);
                    }
                } else if designer_skin::toolbar_search_clear_rect(x, y).contains(pos) {
                    if self.try_commit_focus(now) {
                        self.clear_designer_search();
                    }
                } else if let Some(action) = toolbar_action_at(pos, x, y) {
                    if self.try_commit_focus(now) {
                        self.run_bar_action(action, now);
                    }
                } else if self.config_open
                    && designer_skin::panel_close_rect(x, y, panel_w).contains(pos)
                {
                    if self.try_commit_focus(now) {
                        self.config_open = false;
                        self.editor_actions_menu = false;
                        self.designer_actions_menu = false;
                        self.designer_search_focus = false;
                        self.notify("Конфигурация закрыта", now);
                    }
                } else if self.config_open
                    && designer_skin::panel_pin_rect(x, y, panel_w).contains(pos)
                {
                    if self.try_commit_focus(now) {
                        let next = !panel_pinned;
                        set_designer_panel_pinned(ctx, next);
                        self.notify(
                            if next {
                                "Панель конфигурации закреплена"
                            } else {
                                "Панель конфигурации откреплена"
                            },
                            now,
                        );
                    }
                } else if self.config_open
                    && designer_skin::panel_action_icon_at(pos, x, y, panel_w).is_some()
                {
                    if let Some(icon) = designer_skin::panel_action_icon_at(pos, x, y, panel_w) {
                        if self.try_commit_focus(now) {
                            self.run_designer_panel_action(icon, now, ctx);
                        }
                    }
                } else if self.config_open
                    && (designer_actions_btn_rect(x, y).contains(pos)
                        || designer_actions_add_rect(x, y).contains(pos))
                {
                    if self.try_commit_focus(now) {
                        self.designer_actions_menu = true;
                        self.file_menu_open = false;
                        self.designer_menu = None;
                    }
                } else if file_menu_btn.contains(pos) {
                    self.file_menu_open = true;
                    self.designer_actions_menu = false;
                    self.designer_menu = None;
                } else if btn_close.contains(pos) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                } else if btn_max.contains(pos) {
                    self.maximized = !self.maximized;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(self.maximized));
                } else if btn_min.contains(pos) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                } else if pos.y >= y && pos.y < y + 23.0 && pos.x < x + w - 84.0 {
                    // Title-bar press/drag is handled in `handle_window_chrome`.
                } else if self.config_open
                    && designer_skin::panel_search_clear_rect(x, y, panel_w).contains(pos)
                {
                    if self.try_commit_focus(now) {
                        self.clear_designer_search();
                    }
                } else if self.config_open
                    && pos.x >= x
                    && pos.x < x + panel_w
                    && pos.y >= y + designer_skin::SEARCH_Y
                    && pos.y < y + designer_skin::SEARCH_Y + 19.0
                {
                    if self.try_commit_focus(now) {
                        self.designer_search_focus = true;
                        self.designer_focus = None;
                        self.designer_edit.clear();
                    }
                } else if self.config_open
                    && pos.x >= x
                    && pos.x < x + panel_w
                    && pos.y >= tree_top
                    && pos.y < client_bottom
                {
                    self.designer_search_focus = false;
                    if let Some(geom) = tree_scrollbar {
                        if self.designer_scrollbar_click(pos, &geom, tree_h) {
                            return;
                        }
                    }
                    if !self.try_commit_focus(now) {
                        return;
                    }
                    let idx = ((pos.y - tree_top + self.designer_scroll) / TREE_ROW_H).floor() as i32;
                    if idx >= 0 && (idx as usize) < rows.len() {
                        let row = rows[idx as usize].clone();
                        let row_top = tree_top + (idx as f32) * designer_skin::TREE_ROW_H - self.designer_scroll;
                        let exp = designer_skin::tree_expander_rect(x, row.level, row_top);
                        if row.expandable && exp.contains(pos) {
                            // expander triangle toggles children, keeps selection
                            if self.designer_expanded.contains(&row.key) {
                                self.designer_expanded.remove(&row.key);
                            } else {
                                self.designer_expanded.insert(row.key.clone());
                            }
                        } else {
                            let dbl = row.key == self.designer_last_key && (now - self.last_click) < 1.0;
                            self.last_click = now;
                            self.designer_last_key = row.key.clone();
                            self.designer_sel = row.key.clone();
                            self.editor_actions_menu = false;
                            if dbl {
                                // Real 1C: double-click opens the object's edit
                                // window; child rows jump to the owning object's
                                // tab; configuration branches just expand.
                                if row.key == "root"
                                    || row.key == "common"
                                    || row.key.starts_with("common:")
                                    || row.key.starts_with("subsys:")
                                    || row.key.starts_with("folder:")
                                {
                                    if row.expandable {
                                        if self.designer_expanded.contains(&row.key) {
                                            self.designer_expanded.remove(&row.key);
                                        } else {
                                            self.designer_expanded.insert(row.key.clone());
                                        }
                                    }
                                } else {
                                    self.clear_object_editor_minimized(ctx);
                                    self.open_editor_for_key(&row.key);
                                }
                            }
                        }
                    }
                } else if self.editor_open && ed_hit.rect.contains(pos) {
                    self.handle_object_editor_click(&ed_hit, pos, now, ctx);
                } else if self.editor_focus.is_some() {
                    let _ = self.try_commit_focus(now);
                }
            }
        }
    }

    /// Clear button of the tree search field (panel or toolbar): empties the
    /// query, keeps focus in the search box and drops stale inline edit state.
    pub(super) fn clear_designer_search(&mut self) {
        self.designer_search.clear();
        self.designer_search_focus = true;
        self.designer_focus = None;
        self.designer_edit.clear();
    }

    /// Handle a click on the tree scrollbar: arrows scroll by three rows,
    /// clicks on the track scroll by a page; thumb dragging is tracked via
    /// egui temp memory in `draw_designer`. Returns true when the click was
    /// inside the scrollbar strip (so the row underneath must not react).
    pub(super) fn designer_scrollbar_click(
        &mut self,
        pos: egui::Pos2,
        geom: &designer_skin::TreeScrollbarGeom,
        tree_h: f32,
    ) -> bool {
        if geom.hit_rect == egui::Rect::NOTHING || !geom.hit_rect.contains(pos) {
            return false;
        }
        let max_scroll = geom.max_scroll.max(0.0);
        if geom.up_rect.contains(pos) {
            self.designer_scroll =
                (self.designer_scroll - TREE_SCROLL_STEP).clamp(0.0, max_scroll);
            return true;
        }
        if geom.down_rect.contains(pos) {
            self.designer_scroll =
                (self.designer_scroll + TREE_SCROLL_STEP).clamp(0.0, max_scroll);
            return true;
        }
        if geom.thumb_rect != egui::Rect::NOTHING && geom.thumb_rect.contains(pos) {
            return true;
        }
        if geom.track_rect.contains(pos) && max_scroll > 0.0 {
            let page = (tree_h * 0.9).max(designer_skin::TREE_ROW_H);
            if geom.thumb_rect == egui::Rect::NOTHING || pos.y < geom.thumb_rect.top() {
                self.designer_scroll = (self.designer_scroll - page).clamp(0.0, max_scroll);
            } else {
                self.designer_scroll = (self.designer_scroll + page).clamp(0.0, max_scroll);
            }
            return true;
        }
        true
    }

    /// Scroll offset after dragging the thumb from `start_y` to `pointer_y`.
    pub(super) fn designer_scroll_from_drag(
        start_scroll: f32,
        start_y: f32,
        pointer_y: f32,
        max_scroll: f32,
        thumb_travel: f32,
    ) -> f32 {
        let max_scroll = max_scroll.max(0.0);
        if thumb_travel <= 0.0 || max_scroll <= 0.0 {
            return start_scroll.clamp(0.0, max_scroll);
        }
        (start_scroll + (pointer_y - start_y) * max_scroll / thumb_travel)
            .clamp(0.0, max_scroll)
    }
}

/// Tree scrollbar arrow step (three tree rows, like Windows scrollbars).
pub(super) const TREE_SCROLL_STEP: f32 = designer_skin::TREE_ROW_H * 3.0;

const PANEL_PIN_ID: &str = "remove1c_designer_panel_pinned";
const TREE_SCROLL_DRAG_ID: &str = "remove1c_designer_tree_scroll_drag";

/// Current state of the panel pin toggle (egui temp memory, session-scoped).
/// Pinned: highlighted blue and announced as «закреплена»; the panel is shown
/// as fixed-open (unlike 1C there is no automatic hide animation — this is a
/// clear persisted state toggle with visual highlight and tooltips).
pub(super) fn designer_panel_pinned(ctx: &egui::Context) -> bool {
    ctx.data(|d| {
        d.get_temp::<bool>(egui::Id::new(PANEL_PIN_ID))
            .unwrap_or(false)
    })
}

pub(super) fn set_designer_panel_pinned(ctx: &egui::Context, pinned: bool) {
    ctx.data_mut(|d| {
        d.insert_temp(egui::Id::new(PANEL_PIN_ID), pinned);
    });
}

#[derive(Clone, Copy)]
struct DesignerScrollDrag {
    start_y: f32,
    start_scroll: f32,
    thumb_travel: f32,
}
