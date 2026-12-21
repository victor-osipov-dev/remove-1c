use super::*;

impl App {
    pub(super) fn draw_props_view(
        &mut self,
        p: &egui::Painter,
        rows: &[DRow],
        props_rect: egui::Rect,
        pointer: Option<egui::Pos2>,
        ctx: &egui::Context,
    ) -> PropsHit {
        let mut hit = PropsHit {
            rect: props_rect,
            ..PropsHit::default()
        };
        let Some(pkey) = self.designer_props.clone() else {
            return hit;
        };
        let label = rows
            .iter()
            .find(|r| r.key == pkey)
            .map(|r| r.label.clone())
            .unwrap_or_default();
        let lines = self.designer_props_lines(&pkey);
        // Hit data for fields/modules is only needed when the pointer is over
        // the panel: avoids cloning the whole module source on every frame.
        let interactive = pointer.map(|pt| props_rect.contains(pt)).unwrap_or(false);
        p.rect_filled(props_rect, 0.0, egui::Color32::WHITE);
        let hdr = egui::Rect::from_min_size(props_rect.min, egui::vec2(props_rect.width(), 21.0));
        p.rect_filled(hdr, 0.0, egui::Color32::from_rgb(0xCC, 0xCC, 0xCC));
        let title = if label.is_empty() {
            "Свойства".to_string()
        } else {
            format!("Свойства: {}", label)
        };
        text(p, hdr.left() + 6.0, hdr.top() + 4.0, &title, 13.0, egui::Color32::BLACK);
        hit.close = egui::Rect::from_min_size(
            egui::pos2(hdr.right() - 21.0, hdr.top()),
            egui::vec2(21.0, 21.0),
        );
        p.text(
            hit.close.center(),
            egui::Align2::CENTER_CENTER,
            "✕",
            egui::FontId::proportional(12.0),
            egui::Color32::BLACK,
        );
        hit.editor_btn = egui::Rect::from_min_size(
            egui::pos2(props_rect.left() + 6.0, props_rect.bottom() - 29.0),
            egui::vec2(120.0, 23.0),
        );
        btn(
            p,
            hit.editor_btn,
            "Редактор объекта",
            egui::Color32::WHITE,
            BTN_BORDER,
            false,
        );
        let body = egui::Rect::from_min_max(
            egui::pos2(props_rect.left() + 1.0, hdr.bottom()),
            egui::pos2(props_rect.right() - 1.0, hit.editor_btn.top() - 3.0),
        );
        let content_h: f32 = lines.iter().map(pline_height).sum();
        let pmax = (content_h - body.height()).max(0.0);
        if let Some(pt) = pointer {
            if body.contains(pt) {
                let dy = ctx.input(|i| i.smooth_scroll_delta.y);
                if dy != 0.0 {
                    self.props_scroll -= dy;
                }
            }
        }
        self.props_scroll = self.props_scroll.clamp(0.0, pmax);
        let bp = p.with_clip_rect(body);
        let label_w = 170.0;
        let focus = self.designer_focus.clone();
        let pair_label = egui::Color32::from_rgb(0x4D, 0x4D, 0x4D);
        let mut ly = body.top() + 2.0 - self.props_scroll;
        for line in &lines {
            let h = pline_height(line);
            if ly + h >= body.top() && ly <= body.bottom() {
                match line {
                    PLine::Section(s) => {
                        bp.rect_filled(
                            egui::Rect::from_min_size(
                                egui::pos2(body.left(), ly),
                                egui::vec2(body.width(), TREE_ROW_H),
                            ),
                            0.0,
                            egui::Color32::from_rgb(0xF2, 0xF2, 0xF2),
                        );
                        text(&bp, body.left() + 6.0, ly + 3.0, s, 13.0, egui::Color32::BLACK);
                        text(&bp, body.left() + 6.6, ly + 3.0, s, 13.0, egui::Color32::BLACK);
                    }
                    PLine::Pair(k, v) => {
                        text(&bp, body.left() + 6.0, ly + 3.0, k, 13.0, pair_label);
                        text(&bp, body.left() + label_w, ly + 3.0, v, 13.0, egui::Color32::BLACK);
                    }
                    PLine::Note(s) => {
                        text(&bp, body.left() + label_w, ly + 3.0, s, 11.0, egui::Color32::GRAY);
                    }
                    PLine::Warning(message) => {
                        let warn = egui::Color32::from_rgb(0xA6, 0x2A, 0x00);
                        text(&bp, body.left() + 6.0, ly + 3.0, "⚠", 12.0, warn);
                        text(&bp, body.left() + 20.0, ly + 3.0, message, 11.0, warn);
                    }
                    PLine::Edit {
                        field,
                        label,
                        value,
                    } => {
                        text(&bp, body.left() + 6.0, ly + 3.0, label, 13.0, pair_label);
                        let input = egui::Rect::from_min_size(
                            egui::pos2(body.left() + label_w, ly + 1.0),
                            egui::vec2((body.width() - label_w - 24.0).max(60.0), 17.0),
                        );
                        let focused = focus
                            .as_ref()
                            .map(|(k, f)| k == &pkey && f == field)
                            .unwrap_or(false);
                        let shown = if focused {
                            self.designer_edit.as_str()
                        } else {
                            value.as_str()
                        };
                        draw_prop_input(&bp, input, shown, focused);
                        if interactive {
                        hit.fields.push((input, *field, value.clone()));
                    }
                    }
                    PLine::Module {
                        field,
                        label,
                        text: source,
                    } => {
                        let top = if label.is_empty() {
                            ly + 1.0
                        } else {
                            text(&bp, body.left() + 6.0, ly + 3.0, label, 13.0, pair_label);
                            ly + 19.0
                        };
                        let boxr = egui::Rect::from_min_size(
                            egui::pos2(body.left() + 6.0, top),
                            egui::vec2((body.width() - 30.0).max(100.0), 84.0),
                        );
                        let focused = focus
                            .as_ref()
                            .map(|(k, f)| k == &pkey && f == field)
                            .unwrap_or(false);
                        let shown = if focused {
                            self.designer_edit.as_str()
                        } else {
                            source.as_str()
                        };
                        draw_prop_module(&bp, boxr, shown, focused);
                        if interactive {
                            hit.fields.push((boxr, *field, source.clone()));
                        }
                    }
                    PLine::Type { label, value } => {
                        text(&bp, body.left() + 6.0, ly + 3.0, label, 13.0, pair_label);
                        let r = egui::Rect::from_min_size(
                            egui::pos2(body.left() + label_w, ly + 1.0),
                            egui::vec2(260.0, 17.0),
                        );
                        bp.rect_filled(r, 0.0, egui::Color32::WHITE);
                        bp.rect_stroke(
                            r,
                            0.0,
                            egui::Stroke::new(1.0, BTN_BORDER_A0),
                            egui::StrokeKind::Inside,
                        );
                        text(&bp, r.left() + 4.0, r.top() + 2.0, value, 13.0, egui::Color32::BLACK);
                        text(&bp, r.right() - 14.0, r.top() + 2.0, "▾", 12.0, egui::Color32::BLACK);
                        hit.type_row = Some(r);
                    }
                    PLine::Choice { label, value } => {
                        text(&bp, body.left() + 6.0, ly + 3.0, label, 13.0, pair_label);
                        let r = egui::Rect::from_min_size(
                            egui::pos2(body.left() + label_w, ly + 1.0),
                            egui::vec2(260.0, 17.0),
                        );
                        bp.rect_filled(r, 0.0, egui::Color32::WHITE);
                        bp.rect_stroke(
                            r,
                            0.0,
                            egui::Stroke::new(1.0, BTN_BORDER_A0),
                            egui::StrokeKind::Inside,
                        );
                        text(&bp, r.left() + 4.0, r.top() + 2.0, value, 13.0, egui::Color32::BLACK);
                        text(&bp, r.right() - 14.0, r.top() + 2.0, "▾", 12.0, egui::Color32::BLACK);
                        hit.kind_row = Some(r);
                    }
                    PLine::Check { label, checked } => {
                        text(&bp, body.left() + 6.0, ly + 3.0, label, 13.0, pair_label);
                        let r = egui::Rect::from_min_size(
                            egui::pos2(body.left() + label_w, ly + 2.0),
                            egui::vec2(14.0, 14.0),
                        );
                        bp.rect_filled(r, 0.0, egui::Color32::WHITE);
                        bp.rect_stroke(
                            r,
                            0.0,
                            egui::Stroke::new(1.0, BTN_BORDER_A0),
                            egui::StrokeKind::Inside,
                        );
                        if *checked {
                            bp.line_segment(
                                [egui::pos2(r.left() + 3.0, r.center().y), egui::pos2(r.center().x, r.bottom() - 3.0)],
                                egui::Stroke::new(1.5, egui::Color32::from_rgb(0x2E, 0x6D, 0xB5)),
                            );
                            bp.line_segment(
                                [egui::pos2(r.center().x, r.bottom() - 3.0), egui::pos2(r.right() - 2.0, r.top() + 3.0)],
                                egui::Stroke::new(1.5, egui::Color32::from_rgb(0x2E, 0x6D, 0xB5)),
                            );
                        }
                        hit.actions.push((
                            egui::Rect::from_min_size(
                                egui::pos2(body.left() + label_w, ly),
                                egui::vec2(220.0, TREE_ROW_H),
                            ),
                            PropAction::ToggleRequired,
                        ));
                    }
                    PLine::Buttons(items) => {
                        let mut bx = body.left() + 6.0;
                        for (action, label) in items {
                            let bw = (label.chars().count() as f32 * 7.0 + 18.0).max(64.0);
                            let r = egui::Rect::from_min_size(
                                egui::pos2(bx, ly + 2.0),
                                egui::vec2(bw, 19.0),
                            );
                            btn(&bp, r, label, egui::Color32::WHITE, BTN_BORDER, false);
                            hit.actions.push((r, action.clone()));
                            bx += bw + 4.0;
                        }
                    }
                    PLine::Item { key, label, value } => {
                        let r = egui::Rect::from_min_size(
                            egui::pos2(body.left(), ly),
                            egui::vec2(body.width(), TREE_ROW_H),
                        );
                        text(&bp, body.left() + 6.0, ly + 3.0, label, 13.0, egui::Color32::BLACK);
                        text(
                            &bp,
                            body.left() + label_w,
                            ly + 3.0,
                            value,
                            13.0,
                            egui::Color32::from_rgb(0x4D, 0x4D, 0x4D),
                        );
                        hit.nodes.push((r, key.clone()));
                    }
                }
            }
            ly += h;
        }
        if self.designer_type_menu.is_some() {
            if let Some(anchor) = hit.type_row {
                let options = self.type_options();
                let menu_h = options.len() as f32 * TREE_ROW_H + 4.0;
                let menu = egui::Rect::from_min_size(
                    egui::pos2(
                        anchor.left(),
                        anchor.bottom().min((body.bottom() - menu_h).max(body.top())),
                    ),
                    egui::vec2(260.0, menu_h),
                );
                p.rect_filled(menu, 0.0, egui::Color32::WHITE);
                p.rect_stroke(
                    menu,
                    0.0,
                    egui::Stroke::new(1.0, BTN_BORDER_A0),
                    egui::StrokeKind::Inside,
                );
                for (i, (label, ty)) in options.into_iter().enumerate() {
                    let r = egui::Rect::from_min_size(
                        egui::pos2(menu.left() + 2.0, menu.top() + 2.0 + i as f32 * TREE_ROW_H),
                        egui::vec2(menu.width() - 4.0, TREE_ROW_H),
                    );
                    text(p, r.left() + 4.0, r.top() + 3.0, &label, 13.0, egui::Color32::BLACK);
                    hit.type_entries.push((r, ty));
                }
            }
        }
        if self.designer_kind_menu.is_some() {
            if let Some(anchor) = hit.kind_row {
                let current = match self.parse_node_target(&pkey) {
                    Some(NodeTarget::Form { object, form }) => self
                        .project
                        .as_ref()
                        .and_then(|project| dform(&project.model, &object, &form))
                        .map(|f| f.kind.clone())
                        .unwrap_or(DFormKind::Item),
                    _ => DFormKind::Item,
                };
                let options = form_kind_choices(&current);
                let menu_h = options.len() as f32 * TREE_ROW_H + 4.0;
                let menu = egui::Rect::from_min_size(
                    egui::pos2(
                        anchor.left(),
                        anchor.bottom().min((body.bottom() - menu_h).max(body.top())),
                    ),
                    egui::vec2(260.0, menu_h),
                );
                p.rect_filled(menu, 0.0, egui::Color32::WHITE);
                p.rect_stroke(
                    menu,
                    0.0,
                    egui::Stroke::new(1.0, BTN_BORDER_A0),
                    egui::StrokeKind::Inside,
                );
                for (i, kind) in options.into_iter().enumerate() {
                    let r = egui::Rect::from_min_size(
                        egui::pos2(menu.left() + 2.0, menu.top() + 2.0 + i as f32 * TREE_ROW_H),
                        egui::vec2(menu.width() - 4.0, TREE_ROW_H),
                    );
                    text(
                        p,
                        r.left() + 4.0,
                        r.top() + 3.0,
                        &dform_kind_label(&kind),
                        13.0,
                        egui::Color32::BLACK,
                    );
                    hit.kind_entries.push((r, kind));
                }
            }
        }
        if pmax > 0.0 {
            let sb = egui::Rect::from_min_size(
                egui::pos2(props_rect.right() - 15.0, body.top()),
                egui::vec2(14.0, body.height()),
            );
            p.rect_filled(sb, 0.0, egui::Color32::from_rgb(0xF0, 0xF0, 0xF0));
            let th = (body.height() * body.height() / content_h).clamp(24.0, body.height());
            let ty = body.top() + (self.props_scroll / pmax) * (body.height() - th);
            let thumb = egui::Rect::from_min_size(egui::pos2(sb.left(), ty), egui::vec2(14.0, th));
            p.rect_filled(thumb, 0.0, egui::Color32::from_rgb(0xB5, 0xB5, 0xB5));
            p.rect_stroke(
                thumb,
                0.0,
                egui::Stroke::new(1.0, egui::Color32::from_rgb(0x80, 0x80, 0x80)),
                egui::StrokeKind::Inside,
            );
        }
        p.rect_stroke(
            props_rect,
            0.0,
            egui::Stroke::new(1.0, BTN_BORDER_A0),
            egui::StrokeKind::Inside,
        );
        hit
    }

    // Legacy panel entry point (the panel itself is no longer shown): open the
    // 1C object-editor window for the object owning the node key.
}
