use super::*;

/// egui temp-memory key holding the object name whose editor is minimized.
const OBJECT_EDITOR_MINIMIZED_ID: &str = "remove1c_object_editor_minimized";

/// Cache key of the prepared object-editor tab content: object name, page,
/// cheap tree/model signature and project edit revision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TabCacheKey {
    pub object: String,
    pub tab: ObjTabId,
    pub sig: u64,
    pub revision: u64,
}

impl App {
    /// Object-editing child window of the configurator (real 1C
    /// "Справочник Номенклатура" look): title bar, left vertical page list,
    /// page content and the bottom command bar. Painted over the workspace.
    pub(super) fn draw_object_editor(
        &mut self,
        p: &egui::Painter,
        work_rect: egui::Rect,
        ctx: &egui::Context,
        pointer: Option<egui::Pos2>,
        now: f64,
    ) -> EditorHit {
        let mut hit = EditorHit::default();
        if !self.editor_open {
            return hit;
        }
        let object = self.editor_object.clone();
        let (info, tabs, main_fields, can_delete, can_module) = {
            let Some(project) = self.project.as_ref() else {
                self.editor_open = false;
                return hit;
            };
            let Some(info) = obj_editor::object_info(project, &object) else {
                self.close_object_editor();
                self.clear_object_editor_minimized(ctx);
                return hit;
            };
            let can_module = object_module_source(project, &object).is_some();
            let tabs = obj_editor::tabs_for(project, &object);
            if tabs.is_empty() {
                self.close_object_editor();
                self.clear_object_editor_minimized(ctx);
                return hit;
            }
            let page = self.editor_page.min(tabs.len() - 1);
            self.editor_page = page;
            let tab_id = tabs[page].id;
            let main_fields = if tab_id == ObjTabId::Main {
                obj_editor::main_fields(project, &object)
            } else {
                Vec::new()
            };
            let can_delete = selected_object(&project.model, &format!("obj:{}", object)).is_some();
            (info, tabs, main_fields, can_delete, can_module)
        };
        let page_tab = tabs[self.editor_page];
        let main_page = page_tab.id == ObjTabId::Main;
        // Prepared tab content (sections/rows/actions) is cached per object,
        // tab, model signature and project revision: large objects no longer
        // rebuild every tab section on each repaint.
        let content: Option<std::rc::Rc<obj_editor::TabContent>> = if main_page {
            None
        } else {
            let sig = self.tree_rows_signature();
            let key = TabCacheKey {
                object: object.clone(),
                tab: page_tab.id,
                sig,
                revision: self.project_revision,
            };
            let project = self.project.as_ref().expect("checked above");
            let config = &self.session.db.config;
            let cache = &mut self.editor_tab_cache;
            Some(cache.get_or_build(key, || {
                obj_editor::tab_content_with_config(project, config, &object, page_tab.id)
            }))
        };
        let minimized = self.object_editor_minimized(ctx);

        // ---- floating child window: drag by title, resize by edges --------
        let title_h = 24.0f32;
        let btn_w = 22.0f32;
        if !self.editor_maximized && self.editor_size.is_none() {
            // Freeze the default floating size on first paint so resizing the
            // main window does not reflow the editor content every frame.
            let avail = work_rect.shrink(6.0);
            self.editor_size = Some((
                612.0f32.min(avail.width().max(1.0)),
                625.0f32.min(avail.height().max(1.0)),
            ));
        }
        let mut rect = object_editor_window_rect(
            work_rect,
            self.editor_maximized,
            self.editor_pos,
            self.editor_size,
        );
        if minimized {
            // Minimized child window: only the title bar stays on screen.
            rect = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width(), title_h));
        }
        if let Some(pt) = pointer {
            if !minimized && !self.editor_maximized {
                if let Some(dir) = resize_dir_at(rect, pt, 5.0) {
                    ctx.set_cursor_icon(resize_cursor(dir));
                }
            }
        }
        let pressed = ctx.input(|i| i.pointer.primary_pressed());
        let down = ctx.input(|i| i.pointer.primary_down());
        let dbl = ctx.input(|i| i.pointer.button_double_clicked(egui::PointerButton::Primary));
        let avail = work_rect.shrink(6.0);
        if pressed && !minimized {
            if let Some(pt) = pointer {
                if rect.contains(pt) {
                    let over_buttons = pt.y < rect.top() + title_h
                        && pt.x >= rect.right() - 2.0 - btn_w * 3.0;
                    let dir = if self.editor_maximized || over_buttons {
                        None
                    } else {
                        resize_dir_at(rect, pt, 5.0)
                    };
                    if let Some(d) = dir {
                        self.editor_resize = Some((
                            d,
                            (rect.width(), rect.height()),
                            egui::vec2(rect.left() - avail.left(), rect.top() - avail.top()),
                            pt,
                        ));
                        self.editor_drag = None;
                    } else if !self.editor_maximized
                        && pt.y >= rect.top()
                        && pt.y < rect.top() + title_h
                        && !over_buttons
                    {
                        if dbl {
                            self.editor_maximized = true;
                            self.editor_drag = None;
                        } else {
                            self.editor_drag = Some(pt - rect.min);
                            self.editor_resize = None;
                        }
                    }
                }
            }
        }
        if minimized {
            self.editor_drag = None;
            self.editor_resize = None;
        }
        if let Some(off) = self.editor_drag {
            if down {
                if let Some(pt) = pointer {
                    let nx = (pt.x - off.x).clamp(avail.left(), (avail.right() - rect.width()).max(avail.left()));
                    let ny = (pt.y - off.y).clamp(avail.top(), (avail.bottom() - rect.height()).max(avail.top()));
                    self.editor_pos = Some((nx - avail.left(), ny - avail.top()));
                    rect = egui::Rect::from_min_size(egui::pos2(nx, ny), rect.size());
                }
            } else {
                self.editor_drag = None;
            }
        }
        if let Some((dir, (sw, sh), start_pos, start_pt)) = self.editor_resize {
            if down {
                if let Some(pt) = pointer {
                    use egui::ResizeDirection as RD;
                    let dx = pt.x - start_pt.x;
                    let dy = pt.y - start_pt.y;
                    let min_w = 520.0f32.min(avail.width());
                    let min_h = 430.0f32.min(avail.height());
                    let mut w = sw;
                    let mut h = sh;
                    let mut px = avail.left() + start_pos.x;
                    let mut py = avail.top() + start_pos.y;
                    match dir {
                        RD::East | RD::NorthEast | RD::SouthEast => {
                            w = (sw + dx).clamp(min_w, (avail.right() - px).max(min_w));
                        }
                        RD::West | RD::NorthWest | RD::SouthWest => {
                            let d = dx.clamp(avail.left() - px, sw - min_w);
                            w = sw - d;
                            px += d;
                        }
                        _ => {}
                    }
                    match dir {
                        RD::South | RD::SouthEast | RD::SouthWest => {
                            h = (sh + dy).clamp(min_h, (avail.bottom() - py).max(min_h));
                        }
                        RD::North | RD::NorthEast | RD::NorthWest => {
                            let d = dy.clamp(avail.top() - py, sh - min_h);
                            h = sh - d;
                            py += d;
                        }
                        _ => {}
                    }
                    w = w.min(avail.right() - px).max(min_w.min(avail.width()));
                    h = h.min(avail.bottom() - py).max(min_h.min(avail.height()));
                    self.editor_size = Some((w, h));
                    self.editor_pos = Some((px - avail.left(), py - avail.top()));
                    rect = egui::Rect::from_min_size(egui::pos2(px, py), egui::vec2(w, h));
                }
            } else {
                self.editor_resize = None;
            }
        }
        hit.rect = rect;

        // ---- window frame and title bar --------------------------------------
        p.rect_filled(rect, 0.0, ED_TITLE);
        let client = if minimized {
            egui::Rect::NOTHING
        } else {
            let inner_frame = egui::Rect::from_min_max(
                egui::pos2(rect.left() + 2.0, rect.top() + title_h),
                egui::pos2(rect.right() - 2.0, rect.bottom() - 2.0),
            );
            p.rect_filled(inner_frame, 0.0, ED_DARK);
            let client = inner_frame.shrink(1.0);
            p.rect_filled(client, 0.0, ED_BG);
            client
        };
        hit.title_rect = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width(), title_h));
        draw_ed_object_icon(p, rect.left() + 9.0, rect.top() + 5.0, &info.kind);
        text(p, rect.left() + 29.0, rect.top() + 4.0, &info.window_title, 13.0, egui::Color32::BLACK);
        let bx = rect.right() - 2.0 - 3.0 * btn_w;
        hit.min_btn = egui::Rect::from_min_size(egui::pos2(bx, rect.top()), egui::vec2(btn_w, title_h));
        hit.max_btn = egui::Rect::from_min_size(egui::pos2(bx + btn_w, rect.top()), egui::vec2(btn_w, title_h));
        hit.close_btn = egui::Rect::from_min_size(egui::pos2(bx + 2.0 * btn_w, rect.top()), egui::vec2(btn_w, title_h));
        for (r, g) in [(&hit.min_btn, "−"), (&hit.max_btn, "□"), (&hit.close_btn, "✕")] {
            let is_close = *r == hit.close_btn;
            let is_min = *r == hit.min_btn;
            let hovered = pointer.map(|pt| r.contains(pt)).unwrap_or(false);
            if hovered {
                p.rect_filled(
                    *r,
                    0.0,
                    if is_close {
                        egui::Color32::from_rgb(0xE8, 0x11, 0x23)
                    } else {
                        egui::Color32::from_rgb(0xC6, 0xDA, 0xF2)
                    },
                );
            }
            let color = if hovered && is_close {
                egui::Color32::WHITE
            } else {
                egui::Color32::BLACK
            };
            if minimized && is_min {
                // Restore glyph (two overlapping window outlines).
                let c = r.center();
                let st = egui::Stroke::new(1.0, color);
                let back = egui::Rect::from_min_size(
                    egui::pos2(c.x - 4.5, c.y - 4.5),
                    egui::vec2(6.0, 6.0),
                );
                let front = egui::Rect::from_min_size(
                    egui::pos2(c.x - 1.5, c.y - 1.5),
                    egui::vec2(6.0, 6.0),
                );
                p.rect_stroke(back, 0.0, st, egui::StrokeKind::Middle);
                p.rect_stroke(front, 0.0, st, egui::StrokeKind::Middle);
            } else {
                p.text(
                    r.center(),
                    egui::Align2::CENTER_CENTER,
                    g,
                    egui::FontId::proportional(13.0),
                    color,
                );
            }
        }
        if let Some(pt) = pointer {
            let hint = if hit.close_btn.contains(pt) {
                Some("Закрыть окно")
            } else if minimized
                && (hit.min_btn.contains(pt) || hit.max_btn.contains(pt) || hit.title_rect.contains(pt))
            {
                Some("Восстановить окно")
            } else if !minimized && hit.min_btn.contains(pt) {
                Some("Свернуть окно")
            } else if !minimized && hit.max_btn.contains(pt) {
                Some(if self.editor_maximized {
                    "Восстановить размер"
                } else {
                    "Развернуть окно"
                })
            } else {
                None
            };
            if let Some(txt) = hint {
                designer_skin::draw_hint_tooltip(p, pt, txt, work_rect);
            }
        }
        if minimized {
            return hit;
        }

        // ---- inner tabbed frame ---------------------------------------------
        let frame = egui::Rect::from_min_max(
            egui::pos2(client.left() + 5.0, client.top() + 5.0),
            egui::pos2(client.right() - 8.0, client.bottom() - 30.0),
        );
        p.rect_filled(frame, 0.0, ED_BG);
        p.rect_stroke(
            frame,
            0.0,
            egui::Stroke::new(1.0, ED_BORDER),
            egui::StrokeKind::Inside,
        );

        // Left vertical page list: the selected tab blends into the content
        // pane (same cream), the others are olive buttons with 26px pitch.
        let tab_w = 196.0f32.min((frame.width() - 220.0).max(150.0));
        let content_left = frame.left() + 1.0 + tab_w;
        for (i, tab) in tabs.iter().enumerate() {
            let selected = i == self.editor_page;
            let row_y = if i == 0 {
                frame.top() + 1.0
            } else {
                frame.top() + 26.0 + (i as f32 - 1.0) * 26.0
            };
            let row_h = if selected { 25.0 } else { 26.0 };
            if row_y + row_h > frame.bottom() - 1.0 {
                break;
            }
            let row = egui::Rect::from_min_size(
                egui::pos2(frame.left() + 1.0, row_y),
                egui::vec2(tab_w - 1.0, row_h),
            );
            if selected {
                p.rect_filled(
                    egui::Rect::from_min_size(row.min, egui::vec2(tab_w, row_h)),
                    0.0,
                    ED_BG,
                );
                p.line_segment([row.left_top(), row.left_bottom()], egui::Stroke::new(1.0, ED_BORDER));
                p.line_segment(
                    [
                        egui::pos2(row.left(), row.top()),
                        egui::pos2(row.right() + 1.0, row.top()),
                    ],
                    egui::Stroke::new(1.0, ED_BORDER),
                );
                p.line_segment(
                    [
                        egui::pos2(row.left(), row.bottom() - 0.5),
                        egui::pos2(row.right() + 1.0, row.bottom() - 0.5),
                    ],
                    egui::Stroke::new(1.0, ED_BORDER),
                );
                let tri = [
                    egui::pos2(row.left() + 8.0, row.top() + 8.0),
                    egui::pos2(row.left() + 8.0, row.top() + 16.0),
                    egui::pos2(row.left() + 14.0, row.top() + 12.0),
                ];
                p.add(egui::Shape::convex_polygon(
                    tri.to_vec(),
                    egui::Color32::BLACK,
                    egui::Stroke::NONE,
                ));
            } else {
                let hovered = pointer.map(|pt| row.contains(pt)).unwrap_or(false);
                p.rect_filled(row, 0.0, if hovered { egui::Color32::from_rgb(0xF1, 0xED, 0xD6) } else { ED_TAB });
                p.rect_stroke(
                    row,
                    0.0,
                    egui::Stroke::new(1.0, ED_BORDER),
                    egui::StrokeKind::Inside,
                );
                p.line_segment(
                    [
                        egui::pos2(row.left() + 1.0, row.bottom() - 1.0),
                        egui::pos2(row.right() - 1.0, row.bottom() - 1.0),
                    ],
                    egui::Stroke::new(1.0, ED_TAB_LINE),
                );
            }
            text(p, row.left() + 22.0, row.top() + 5.0, tab.title, 13.0, egui::Color32::BLACK);
            hit.tabs.push((row, i));
        }

        let pane = egui::Rect::from_min_max(
            egui::pos2(content_left, frame.top() + 1.0),
            egui::pos2(frame.right() - 1.0, frame.bottom() - 1.0),
        );
        hit.pane = pane;

        // ---- page content ----------------------------------------------------
        if main_page {
            // Measured against the live 1C «Справочник Номенклатура» window:
            // label x = pane+24, input x = pane+129, input width to frame-8.
            let base = frame.top();
            let label_x = pane.left() + 24.0;
            let input_x = pane.left() + 129.0;
            let input_w = (frame.right() - 8.0 - input_x).max(120.0);
            let tops = [11.0f32, 46.0, 81.0, 166.0, 221.0, 271.0, 321.0];
            for (i, field) in main_fields.iter().enumerate() {
                let multiline = field.multiline;
                let top = if multiline {
                    base + 356.0
                } else {
                    base + tops.get(i).copied().unwrap_or(356.0)
                };
                let h = if multiline { 85.0 } else { 24.0 };
                let input = egui::Rect::from_min_size(egui::pos2(input_x, top), egui::vec2(input_w, h));
                let label = format!("{}:", field.label);
                let ly = if i <= 2 { input.top() + 4.0 } else { input.top() - 20.0 };
                text(p, label_x, ly, &label, 13.0, egui::Color32::BLACK);
                p.rect_filled(input, 0.0, egui::Color32::WHITE);
                p.rect_stroke(
                    input,
                    0.0,
                    egui::Stroke::new(1.0, if field.editable { ED_BORDER } else { egui::Color32::from_rgb(0xC9, 0xC4, 0xAD) }),
                    egui::StrokeKind::Inside,
                );
                let focus = EditorFocus::Main(field.key.to_string());
                let focused = self.editor_focus.as_ref() == Some(&focus);
                let shown: &str = if focused {
                    self.editor_edit.as_str()
                } else {
                    field.value.as_str()
                };
                let inner = input.shrink(2.0);
                let cp = p.with_clip_rect(inner);
                if multiline {
                    for (li, line) in shown.split('\n').enumerate() {
                        let ly2 = inner.top() + 2.0 + li as f32 * 17.0;
                        text(&cp, inner.left() + 2.0, ly2, line, 13.0, egui::Color32::BLACK);
                    }
                    if focused {
                        let lines: Vec<&str> = shown.split('\n').collect();
                        let last = lines.last().copied().unwrap_or("");
                        let w = p
                            .layout_no_wrap(last.to_string(), egui::FontId::proportional(13.0), egui::Color32::BLACK)
                            .size()
                            .x;
                        let lx = inner.left() + 2.0 + w;
                        let ly2 = inner.top() + 2.0 + lines.len().saturating_sub(1) as f32 * 17.0;
                        p.line_segment(
                            [egui::pos2(lx + 1.0, ly2), egui::pos2(lx + 1.0, ly2 + 15.0)],
                            egui::Stroke::new(1.0, egui::Color32::BLACK),
                        );
                    }
                } else {
                    let caret = if focused { self.editor_caret } else { 0 };
                    let anchor = if focused { self.editor_sel_anchor } else { None };
                    draw_ed_text_line(
                        p,
                        inner,
                        shown,
                        focused,
                        caret,
                        anchor,
                        &mut self.editor_scroll_x,
                    );
                }
                hit.fields.push((
                    input,
                    focus,
                    field.value.clone(),
                    field.editable,
                    field.note.unwrap_or("").to_string(),
                ));
            }
        } else if let Some(content) = &content {
            if page_tab.id == ObjTabId::Subsystems {
                let cfg = &self.session.db.config;
                let sub_rows =
                    collect_sub_check_rows(cfg, &object, &self.editor_sub_expanded);
                let row_h = 21.0f32;
                let total_h = 28.0 + sub_rows.len() as f32 * row_h + 10.0;
                if let Some(pt) = pointer {
                    if pane.contains(pt) {
                        let dy = ctx.input(|i| i.smooth_scroll_delta.y);
                        if dy != 0.0 {
                            self.editor_scroll -= dy;
                        }
                    }
                }
                let scroll_max = (total_h - (pane.height() - 4.0)).max(0.0);
                self.editor_scroll = self.editor_scroll.clamp(0.0, scroll_max);
                let cp = p.with_clip_rect(pane);
                let left = pane.left() + 10.0;
                let right = pane.right() - 10.0;
                let top = pane.top() + 8.0;
                let mut y = top - self.editor_scroll;
                let noun = if cfg
                    .objects
                    .iter()
                    .any(|o| o.name == object && o.kind == ObjectKind::Catalog)
                {
                    "справочник"
                } else if cfg
                    .objects
                    .iter()
                    .any(|o| o.name == object && o.kind == ObjectKind::Document)
                {
                    "документ"
                } else {
                    "объект"
                };
                if y + 20.0 > pane.top() && y < pane.bottom() {
                    text(
                        &cp,
                        left + 6.0,
                        y + 2.0,
                        &format!("Подсистемы, в которых участвует {}:", noun),
                        13.0,
                        egui::Color32::BLACK,
                    );
                }
                y += 26.0;
                // light frame around the checklist (fixed inside the pane)
                cp.rect_stroke(
                    egui::Rect::from_min_max(
                        egui::pos2(left, top + 24.0),
                        egui::pos2(right, pane.bottom() - 4.0),
                    ),
                    0.0,
                    egui::Stroke::new(1.0, egui::Color32::from_rgb(0xD0, 0xC9, 0xAA)),
                    egui::StrokeKind::Inside,
                );
                let line_col = egui::Color32::from_rgb(0x4D, 0x4A, 0x3A);
                let frame_col = egui::Color32::from_rgb(0x8C, 0x88, 0x74);
                for row in &sub_rows {
                    if y + row_h >= pane.top() && y <= pane.bottom() {
                        let indent = left + 12.0 + row.level as f32 * 18.0;
                        let exp = egui::Rect::from_min_size(
                            egui::pos2(indent, y + 4.0),
                            egui::vec2(11.0, 11.0),
                        );
                        if row.has_children {
                            cp.rect_stroke(
                                exp,
                                egui::CornerRadius::same(1),
                                egui::Stroke::new(1.0, frame_col),
                                egui::StrokeKind::Inside,
                            );
                            let cy = exp.center().y.round() + 0.5;
                            cp.line_segment(
                                [egui::pos2(exp.left() + 2.5, cy), egui::pos2(exp.right() - 2.5, cy)],
                                egui::Stroke::new(1.0, line_col),
                            );
                            if !row.expanded {
                                let cx = exp.center().x.round() + 0.5;
                                cp.line_segment(
                                    [
                                        egui::pos2(cx, exp.top() + 2.5),
                                        egui::pos2(cx, exp.bottom() - 2.5),
                                    ],
                                    egui::Stroke::new(1.0, line_col),
                                );
                            }
                            hit.sub_toggles.push((exp.expand(2.0), row.guid.clone()));
                        }
                        let cb = egui::Rect::from_min_size(
                            egui::pos2(indent + 17.0, y + 4.0),
                            egui::vec2(13.0, 13.0),
                        );
                        cp.rect_filled(cb, 0.0, egui::Color32::WHITE);
                        cp.rect_stroke(
                            cb,
                            0.0,
                            egui::Stroke::new(1.0, frame_col),
                            egui::StrokeKind::Inside,
                        );
                        if row.checked {
                            let blue = egui::Color32::from_rgb(0x1C, 0x5F, 0xD6);
                            cp.line_segment(
                                [
                                    egui::pos2(cb.left() + 2.5, cb.top() + 6.5),
                                    egui::pos2(cb.left() + 5.2, cb.top() + 9.6),
                                ],
                                egui::Stroke::new(1.8, blue),
                            );
                            cp.line_segment(
                                [
                                    egui::pos2(cb.left() + 5.2, cb.top() + 9.6),
                                    egui::pos2(cb.right() - 2.5, cb.top() + 3.0),
                                ],
                                egui::Stroke::new(1.8, blue),
                            );
                        }
                        text(
                            &cp,
                            cb.right() + 6.0,
                            y + 3.0,
                            &row.label,
                            13.0,
                            egui::Color32::BLACK,
                        );
                    }
                    y += row_h;
                }
            } else {
            let has = |a: ObjAction| content.actions.contains(&a);
            let mut toolbar: Vec<(EditorAddAction, String)> = Vec::new();
            match page_tab.id {
                ObjTabId::Data => {
                    if has(ObjAction::AddAttribute) {
                        toolbar.push((EditorAddAction::Attribute, "Добавить реквизит".into()));
                    }
                    if has(ObjAction::AddTabularSection) {
                        toolbar.push((EditorAddAction::TabularSection, "Добавить табличную часть".into()));
                    }
                    if has(ObjAction::AddDimension) {
                        toolbar.push((EditorAddAction::Dimension, "Добавить измерение".into()));
                    }
                    if has(ObjAction::AddResource) {
                        toolbar.push((EditorAddAction::Resource, "Добавить ресурс".into()));
                    }
                }
                ObjTabId::Forms => {
                    if has(ObjAction::AddForm) {
                        toolbar.push((EditorAddAction::Form, "Добавить".into()));
                    }
                }
                _ => {}
            }
            let model_form_names: Vec<String> = self
                .project
                .as_ref()
                .map(|project| obj_editor::form_list(project, &object))
                .unwrap_or_default();
            let form_editor_target: Option<String> = if page_tab.id == ObjTabId::Forms {
                content
                    .sections
                    .iter()
                    .find(|s| s.title == "Формы")
                    .and_then(|s| {
                        self.editor_sel.and_then(|(si, ri)| {
                            if content.sections.get(si).map(|sec| sec.title.as_str())
                                == Some("Формы")
                            {
                                s.rows.get(ri).map(|row| row.id.clone())
                            } else {
                                None
                            }
                        })
                    })
                    .filter(|name| model_form_names.iter().any(|known| known == name))
                    .or_else(|| model_form_names.first().cloned())
            } else {
                None
            };
            let toolbar_h = if toolbar.is_empty() && form_editor_target.is_none() {
                0.0
            } else {
                32.0
            };
            let mut total_h = 10.0 + toolbar_h;
            for sec in &content.sections {
                total_h += 22.0;
                if !sec.columns.is_empty() {
                    total_h += 22.0 + sec.rows.len().max(1) as f32 * 22.0;
                } else {
                    total_h += sec.fields.len() as f32 * 30.0;
                }
                total_h += 10.0;
            }
            if let Some(pt) = pointer {
                if pane.contains(pt) {
                    let dy = ctx.input(|i| i.smooth_scroll_delta.y);
                    if dy != 0.0 {
                        self.editor_scroll -= dy;
                    }
                }
            }
            let scroll_max = (total_h - (pane.height() - 4.0)).max(0.0);
            self.editor_scroll = self.editor_scroll.clamp(0.0, scroll_max);
            let cp = p.with_clip_rect(pane);
            let left = pane.left() + 16.0;
            let right = pane.right() - 12.0;
            let mut y = pane.top() + 8.0 - self.editor_scroll;
            if !toolbar.is_empty() || form_editor_target.is_some() {
                let mut bx = left;
                for (action, label) in &toolbar {
                    let w = (label.chars().count() as f32 * 7.2 + 22.0).max(70.0);
                    let r = egui::Rect::from_min_size(egui::pos2(bx, y), egui::vec2(w, 22.0));
                    if r.bottom() > pane.top() && r.top() < pane.bottom() {
                        draw_ed_button(&cp, r, label, true, false, false, pointer);
                        hit.add_buttons.push((r, action.clone()));
                    }
                    bx += w + 8.0;
                }
                if let Some(target_form) = &form_editor_target {
                    let label = "Редактор формы";
                    let w = (label.chars().count() as f32 * 7.2 + 22.0).max(90.0);
                    let r = egui::Rect::from_min_size(egui::pos2(bx, y), egui::vec2(w, 22.0));
                    if r.bottom() > pane.top() && r.top() < pane.bottom() {
                        draw_ed_button(&cp, r, label, true, false, false, pointer);
                        if pressed && pointer.is_some_and(|pt| r.contains(pt)) {
                            if self.try_commit_focus(now) {
                                self.open_form_editor(ctx, &object, target_form);
                            }
                        }
                    }
                }
                y += toolbar_h;
            }
            if content.sections.is_empty() {
                let empty_msg = match page_tab.id {
                    ObjTabId::FunctionalOptions
                    | ObjTabId::Commands
                    | ObjTabId::Templates
                    | ObjTabId::Hierarchy
                    | ObjTabId::Owners
                    | ObjTabId::InputField
                    | ObjTabId::BasedOn
                    | ObjTabId::Journals
                    | ObjTabId::Registrars
                    | ObjTabId::DataExchange
                    | ObjTabId::Sequences
                    | ObjTabId::Rights => "Нет данных.",
                    _ => "Нет данных: раздел не загружен в модель конфигурации.",
                };
                text(
                    &cp,
                    left,
                    (pane.top() + 16.0).max(y),
                    empty_msg,
                    13.0,
                    egui::Color32::from_rgb(0x80, 0x7C, 0x68),
                );
            }
            for (si, sec) in content.sections.iter().enumerate() {
                if y + 22.0 > pane.top() && y < pane.bottom() {
                    text(&cp, left, y + 2.0, &sec.title, 13.0, egui::Color32::from_rgb(0x33, 0x30, 0x20));
                }
                y += 22.0;
                if !sec.columns.is_empty() {
                    let allow_remove = match (page_tab.id, sec.title.as_str()) {
                        (ObjTabId::Data, "Реквизиты") => has(ObjAction::RemoveAttribute),
                        (ObjTabId::Data, "Табличные части") => has(ObjAction::RemoveTabularSection),
                        (ObjTabId::Data, t) if t.starts_with("Реквизиты табличной части «") => {
                            has(ObjAction::RemoveTabularAttribute)
                        }
                        (ObjTabId::Data, "Измерения") => has(ObjAction::RemoveDimension),
                        (ObjTabId::Data, "Ресурсы") => has(ObjAction::RemoveResource),
                        (ObjTabId::Forms, "Формы") => has(ObjAction::RemoveForm),
                        _ => false,
                    };
                    let has_rm = allow_remove && sec.rows.iter().any(|r| r.editable);
                    let table_w = (right - left).max(100.0);
                    let usable = table_w - if has_rm { 26.0 } else { 0.0 };
                    let n = sec.columns.len().max(1);
                    let col_widths: Vec<f32> = match n {
                        1 => vec![usable],
                        2 => vec![usable * 0.62, usable * 0.38],
                        3 => vec![usable * 0.42, usable * 0.28, usable * 0.30],
                        4 => vec![usable * 0.27, usable * 0.21, usable * 0.28, usable * 0.24],
                        _ => vec![usable / n as f32; n],
                    };
                    if y + 22.0 > pane.top() && y < pane.bottom() {
                        let hdr = egui::Rect::from_min_size(egui::pos2(left, y), egui::vec2(table_w, 22.0));
                        cp.rect_filled(hdr, 0.0, egui::Color32::from_rgb(0xF0, 0xED, 0xD9));
                        let mut cx = left;
                        for (ci, col) in sec.columns.iter().enumerate() {
                            let cw = col_widths.get(ci).copied().unwrap_or(60.0);
                            text(&cp, cx + 4.0, y + 3.0, col, 12.0, egui::Color32::from_rgb(0x4D, 0x4A, 0x3A));
                            cx += cw;
                        }
                        cp.line_segment(
                            [egui::pos2(left, y + 21.5), egui::pos2(left + table_w, y + 21.5)],
                            egui::Stroke::new(1.0, ED_BORDER),
                        );
                    }
                    y += 22.0;
                    if sec.rows.is_empty() {
                        if y + 20.0 > pane.top() && y < pane.bottom() {
                            text(
                                &cp,
                                left + 4.0,
                                y + 3.0,
                                "(нет записей)",
                                12.0,
                                egui::Color32::from_rgb(0x8A, 0x86, 0x70),
                            );
                        }
                        y += 22.0;
                    }
                    for (ri, row) in sec.rows.iter().enumerate() {
                        let row_rect = egui::Rect::from_min_size(egui::pos2(left, y), egui::vec2(table_w, 22.0));
                        if y + 22.0 >= pane.top() && y <= pane.bottom() {
                            let selected = self.editor_sel == Some((si, ri));
                            if selected {
                                cp.rect_filled(row_rect, 0.0, ED_SEL);
                            }
                            let mut cx = left;
                            let fg = if selected { egui::Color32::WHITE } else { egui::Color32::BLACK };
                            for (ci, cell) in row.cells.iter().enumerate() {
                                let cw = col_widths.get(ci).copied().unwrap_or(60.0);
                                let cell_rect = egui::Rect::from_min_size(egui::pos2(cx, y), egui::vec2((cw - 2.0).max(4.0), 22.0));
                                let ccp = cp.with_clip_rect(cell_rect);
                                let shown_cell = fit_text_ellipsis(p, cell, (cw - 8.0).max(4.0));
                                text(&ccp, cx + 4.0, y + 3.0, &shown_cell, 13.0, fg);
                                cx += cw;
                            }
                            cp.line_segment(
                                [egui::pos2(left, y + 21.5), egui::pos2(left + table_w, y + 21.5)],
                                egui::Stroke::new(1.0, egui::Color32::from_rgb(0xE3, 0xDE, 0xC6)),
                            );
                            if allow_remove {
                                if let Some(rm) = editor_row_remove_action(page_tab.id, &sec.title, row) {
                                    let rb = egui::Rect::from_min_size(egui::pos2(right - 20.0, y + 2.0), egui::vec2(18.0, 18.0));
                                    let hov = pointer.map(|pt| rb.contains(pt)).unwrap_or(false);
                                    cp.rect_filled(
                                        rb,
                                        2.0,
                                        if hov { egui::Color32::from_rgb(0xF3, 0xE9, 0xE0) } else { egui::Color32::WHITE },
                                    );
                                    cp.rect_stroke(
                                        rb,
                                        2.0,
                                        egui::Stroke::new(1.0, egui::Color32::from_rgb(0xBC, 0xB5, 0x92)),
                                        egui::StrokeKind::Inside,
                                    );
                                    cp.text(
                                        rb.center(),
                                        egui::Align2::CENTER_CENTER,
                                        "×",
                                        egui::FontId::proportional(13.0),
                                        if hov {
                                            egui::Color32::from_rgb(0xA6, 0x2A, 0x00)
                                        } else {
                                            egui::Color32::from_rgb(0x60, 0x50, 0x30)
                                        },
                                    );
                                    hit.remove_buttons.push((rb, rm));
                                }
                            }
                            hit.rows.push((row_rect, si, ri, row.id.clone()));
                        }
                        y += 22.0;
                    }
                } else {
                    for f in &sec.fields {
                        let label_x = left + 4.0;
                        let input_x = left + 220.0f32.min((right - left) * 0.45);
                        let input_w = (right - input_x).max(140.0).min(320.0);
                        if y + 28.0 >= pane.top() && y <= pane.bottom() {
                            text(&cp, label_x, y + 4.0, &f.label, 13.0, egui::Color32::BLACK);
                            let input = egui::Rect::from_min_size(egui::pos2(input_x, y), egui::vec2(input_w, 24.0));
                            cp.rect_filled(input, 0.0, egui::Color32::WHITE);
                            cp.rect_stroke(
                                input,
                                0.0,
                                egui::Stroke::new(1.0, ED_BORDER),
                                egui::StrokeKind::Inside,
                            );
                            let focus = EditorFocus::Tab { tab: page_tab.id, field: f.id.clone() };
                            let focused = self.editor_focus.as_ref() == Some(&focus);
                            let shown = if focused { self.editor_edit.as_str() } else { f.value.as_str() };
                            let inner = input.shrink(2.0);
                            let caret = if focused { self.editor_caret } else { 0 };
                            let anchor = if focused { self.editor_sel_anchor } else { None };
                            draw_ed_text_line(
                                p,
                                inner,
                                shown,
                                focused,
                                caret,
                                anchor,
                                &mut self.editor_scroll_x,
                            );
                            let note = if f.editable { String::new() } else { "Поле только для чтения".to_string() };
                            hit.fields.push((input, focus, f.value.clone(), f.editable, note));
                        }
                        y += 30.0;
                    }
                }
                y += 10.0;
            }
            }
        }

        // ---- bottom command bar ---------------------------------------------
        let btn_h = 24.0f32;
        let bw = 95.0f32;
        let by = frame.bottom() + 1.0;
        let x4 = frame.right() - bw;
        let x3 = x4 - bw - 7.0;
        let x2 = x3 - bw - 7.0;
        let x1 = x2 - bw - 7.0;
        let x0 = (x1 - bw - 8.0).max(frame.left() + 6.0);
        hit.actions_btn = egui::Rect::from_min_size(egui::pos2(x0, by), egui::vec2(bw, btn_h));
        draw_ed_button(p, hit.actions_btn, "Действия", true, self.editor_actions_menu, true, pointer);
        hit.prev = egui::Rect::from_min_size(egui::pos2(x1, by), egui::vec2(bw, btn_h));
        hit.prev_enabled = self.editor_page > 0;
        draw_ed_button(p, hit.prev, "<Назад", hit.prev_enabled, false, false, pointer);
        hit.next = egui::Rect::from_min_size(egui::pos2(x2, by), egui::vec2(bw, btn_h));
        hit.next_enabled = self.editor_page + 1 < tabs.len();
        draw_ed_button(p, hit.next, "Далее>", hit.next_enabled, false, false, pointer);
        hit.close_bottom = egui::Rect::from_min_size(egui::pos2(x3, by), egui::vec2(bw, btn_h));
        draw_ed_button(p, hit.close_bottom, "Закрыть", true, false, false, pointer);
        hit.help = egui::Rect::from_min_size(egui::pos2(x4, by), egui::vec2(bw, btn_h));
        draw_ed_button(p, hit.help, "Справка", true, false, false, pointer);

        // «Действия» dropdown (opens upward from the button).
        if self.editor_actions_menu {
            let items: Vec<(EditorMenuItem, &str, bool)> = vec![
                (EditorMenuItem::OpenModule, "Открыть модуль объекта", can_module),
                (EditorMenuItem::DeleteObject, "Удалить объект", can_delete),
                (EditorMenuItem::CloseWindow, "Закрыть окно", true),
            ];
            let mw = 200.0f32;
            let mh = items.len() as f32 * 24.0 + 6.0;
            let menu = egui::Rect::from_min_size(
                egui::pos2(
                    hit.actions_btn.left(),
                    (hit.actions_btn.top() - mh - 2.0).max(frame.top() + 2.0),
                ),
                egui::vec2(mw, mh),
            );
            p.rect_filled(menu, 2.0, egui::Color32::WHITE);
            p.rect_stroke(
                menu,
                2.0,
                egui::Stroke::new(1.0, egui::Color32::from_rgb(0xBC, 0xB5, 0x92)),
                egui::StrokeKind::Inside,
            );
            let mut iy = menu.top() + 3.0;
            for (item, label, enabled) in items {
                let r = egui::Rect::from_min_size(egui::pos2(menu.left() + 2.0, iy), egui::vec2(mw - 4.0, 24.0));
                if enabled && pointer.map(|pt| r.contains(pt)).unwrap_or(false) {
                    p.rect_filled(r, 0.0, egui::Color32::from_rgb(0xCE, 0xE0, 0xF5));
                }
                text(
                    p,
                    r.left() + 8.0,
                    r.top() + 4.0,
                    label,
                    13.0,
                    if enabled { egui::Color32::BLACK } else { egui::Color32::from_rgb(0x99, 0x96, 0x86) },
                );
                hit.action_items.push((r, item));
                iy += 24.0;
            }
            hit.actions_menu = menu;
        }
        let _ = now;
        hit
    }


    /// Name of the object whose editor window is minimized in this egui
    /// context (`None` when the window is not minimized).
    pub(super) fn object_editor_minimized(&self, ctx: &egui::Context) -> bool {
        !self.editor_object.is_empty()
            && ctx
                .data(|d| d.get_temp::<String>(egui::Id::new(OBJECT_EDITOR_MINIMIZED_ID)))
                .map(|name| name == self.editor_object)
                .unwrap_or(false)
    }

    pub(super) fn set_object_editor_minimized(&mut self, ctx: &egui::Context) {
        let name = self.editor_object.clone();
        ctx.data_mut(|d| {
            d.insert_temp(egui::Id::new(OBJECT_EDITOR_MINIMIZED_ID), name);
        });
    }

    pub(super) fn clear_object_editor_minimized(&mut self, ctx: &egui::Context) {
        ctx.data_mut(|d| d.remove::<String>(egui::Id::new(OBJECT_EDITOR_MINIMIZED_ID)));
    }

    /// Click handling of the object-editor child window.
    pub(super) fn handle_object_editor_click(&mut self, hit: &EditorHit, pos: egui::Pos2, now: f64, ctx: &egui::Context) {
        if !hit.rect.contains(pos) {
            return;
        }
        let minimized = self.object_editor_minimized(ctx);
        if minimized {
            if hit.close_btn.contains(pos) {
                if self.try_commit_focus(now) {
                    self.close_object_editor();
                    self.clear_object_editor_minimized(ctx);
                }
                return;
            }
            if hit.min_btn.contains(pos)
                || hit.max_btn.contains(pos)
                || hit.title_rect.contains(pos)
            {
                self.clear_object_editor_minimized(ctx);
            }
            return;
        }
        if self.editor_actions_menu {
            if let Some((_, item)) = hit.action_items.iter().find(|(r, _)| r.contains(pos)) {
                let item = *item;
                self.run_editor_menu_item(item, now);
                return;
            }
            if !hit.actions_btn.contains(pos) && !hit.actions_menu.contains(pos) {
                self.editor_actions_menu = false;
                return;
            }
        }
        if hit.actions_btn.contains(pos) {
            if self.try_commit_focus(now) {
                self.editor_actions_menu = !self.editor_actions_menu;
            }
            return;
        }
        if hit.close_btn.contains(pos) || hit.close_bottom.contains(pos) {
            if self.try_commit_focus(now) {
                self.close_object_editor();
                self.clear_object_editor_minimized(ctx);
            }
            return;
        }
        if hit.min_btn.contains(pos) {
            if self.try_commit_focus(now) {
                self.editor_actions_menu = false;
                self.editor_drag = None;
                self.editor_resize = None;
                self.set_object_editor_minimized(ctx);
            }
            return;
        }
        if hit.max_btn.contains(pos) {
            if self.try_commit_focus(now) {
                self.editor_maximized = !self.editor_maximized;
            }
            return;
        }
        if hit.help.contains(pos) {
            self.designer_help = true;
            return;
        }
        if let Some((_, guid)) = hit.sub_toggles.iter().find(|(r, _)| r.contains(pos)) {
            if self.try_commit_focus(now) {
                let g = guid.clone();
                if !self.editor_sub_expanded.remove(&g) {
                    self.editor_sub_expanded.insert(g);
                }
            }
            return;
        }
        if let Some((_, idx)) = hit.tabs.iter().find(|(r, _)| r.contains(pos)) {
            if self.try_commit_focus(now) && *idx != self.editor_page {
                self.editor_page = *idx;
                self.editor_scroll = 0.0;
                self.editor_sel = None;
            }
            return;
        }
        if hit.prev.contains(pos) {
            if hit.prev_enabled && self.try_commit_focus(now) {
                self.editor_page -= 1;
                self.editor_scroll = 0.0;
                self.editor_sel = None;
            }
            return;
        }
        if hit.next.contains(pos) {
            if hit.next_enabled && self.try_commit_focus(now) {
                self.editor_page += 1;
                self.editor_scroll = 0.0;
                self.editor_sel = None;
            }
            return;
        }
        if let Some((_, action)) = hit.add_buttons.iter().find(|(r, _)| r.contains(pos)) {
            if self.try_commit_focus(now) {
                let action = action.clone();
                self.run_editor_add(action, now);
            }
            return;
        }
        if let Some((_, action)) = hit.remove_buttons.iter().find(|(r, _)| r.contains(pos)) {
            if self.try_commit_focus(now) {
                let action = action.clone();
                self.run_editor_remove(action, now);
            }
            return;
        }
        if let Some((rect, focus, value, editable, note)) = hit.fields.iter().find(|(r, ..)| r.contains(pos)) {
            let rect = *rect;
            let focus = focus.clone();
            let value = value.clone();
            let editable = *editable;
            let note = note.clone();
            if !editable {
                let _ = self.try_commit_focus(now);
                let msg = if note.is_empty() {
                    "Поле нельзя изменить в этой конфигурации".to_string()
                } else {
                    format!("Поле только для просмотра: {}", note)
                };
                self.notify(msg, now);
                return;
            }
            if self.editor_focus.as_ref() == Some(&focus) {
                // Already editing: place the caret at the clicked character.
                let rel_x = pos.x - (rect.left() + 2.0 - self.editor_scroll_x);
                self.editor_caret = ed_caret_at(ctx, &self.editor_edit, rel_x);
                self.editor_sel_anchor = None;
                return;
            }
            if self.try_commit_focus(now) {
                self.start_editor_focus(focus, value);
            }
            return;
        }
        if let Some((_, si, ri, _)) = hit.rows.iter().find(|(r, ..)| r.contains(pos)) {
            if self.try_commit_focus(now) {
                self.editor_sel = Some((*si, *ri));
            }
            return;
        }
        // Clicking anywhere else in the window commits the edited field.
        let _ = self.try_commit_focus(now);
    }
}
