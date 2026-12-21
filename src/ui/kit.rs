//! Drawing kit: reusable egui primitives shared by all screens. New screens
//! must compose these instead of re-implementing rectangles/text.

use super::skin::{
    BTN_BORDER, BTN_BORDER_A0, BTN_FILL, BTN_TEXT, PRIMARY_BORDER_DARK, PRIMARY_GRAD_BOT,
    PRIMARY_GRAD_MID, PRIMARY_GRAD_TOP, TITLE_SEARCH_BORDER, TITLE_SEARCH_FILL, TITLE_SEARCH_PH,
};
use eframe::egui;

/// Left-top aligned proportional text.
pub fn text(p: &egui::Painter, x: f32, y: f32, s: &str, size: f32, color: egui::Color32) {
    p.text(
        egui::pos2(x, y),
        egui::Align2::LEFT_TOP,
        s,
        egui::FontId::proportional(size),
        color,
    );
}

/// Right-top aligned black text (numbers in tables).
pub fn text_right(p: &egui::Painter, right: f32, y: f32, s: &str, size: f32) {
    p.text(
        egui::pos2(right, y),
        egui::Align2::RIGHT_TOP,
        s,
        egui::FontId::proportional(size),
        egui::Color32::BLACK,
    );
}

/// Standard 1C button: flat fill, 1px inside border, centered label (14px bold
/// for primary buttons, 13px otherwise).
pub fn btn(
    p: &egui::Painter,
    r: egui::Rect,
    label: &str,
    fill: egui::Color32,
    border: egui::Color32,
    bold: bool,
) {
    p.rect_filled(r, 0.0, fill);
    p.rect_stroke(
        r,
        0.0,
        egui::Stroke::new(1.0, border),
        egui::StrokeKind::Inside,
    );
    let size = if bold { 14.0 } else { 13.0 };
    p.text(
        r.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(size),
        egui::Color32::BLACK,
    );
}

/// Standard secondary 1C button (Записать, Провести, Еще, …): measured
/// `#F6F6F6` fill, `#B2B2B2` border and `#4D4D4D` 13px label.
pub fn btn_secondary(p: &egui::Painter, r: egui::Rect, label: &str) {
    p.rect_filled(r, 0.0, BTN_FILL);
    p.rect_stroke(
        r,
        0.0,
        egui::Stroke::new(1.0, BTN_BORDER),
        egui::StrokeKind::Inside,
    );
    p.text(
        r.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(13.0),
        BTN_TEXT,
    );
}

/// Standard primary 1C button (Провести и закрыть, Выбрать, Да): vertical
/// `#FFE83A -> #FCE41E -> #EDD100` gradient with a `#776900` border.
pub fn btn_primary(p: &egui::Painter, r: egui::Rect, label: &str) {
    let bands = [PRIMARY_GRAD_TOP, PRIMARY_GRAD_MID, PRIMARY_GRAD_BOT];
    let band_h = r.height() / bands.len() as f32;
    for (i, c) in bands.iter().enumerate() {
        // +1px on each band but the last so the bands meet without a seam
        let h = if i + 1 == bands.len() { band_h } else { band_h + 1.0 };
        p.rect_filled(
            egui::Rect::from_min_size(
                egui::pos2(r.left(), r.top() + i as f32 * band_h),
                egui::vec2(r.width(), h),
            ),
            0.0,
            *c,
        );
    }
    p.rect_stroke(
        r,
        0.0,
        egui::Stroke::new(1.0, PRIMARY_BORDER_DARK),
        egui::StrokeKind::Inside,
    );
    p.text(
        r.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(13.0),
        BTN_TEXT,
    );
}

/// Read-only search box placeholder.
pub fn searchbox(p: &egui::Painter, r: egui::Rect) {
    p.rect_filled(r, 0.0, egui::Color32::WHITE);
    p.rect_stroke(
        r,
        0.0,
        egui::Stroke::new(1.0, BTN_BORDER_A0),
        egui::StrokeKind::Inside,
    );
    // Real 1C puts the placeholder 3px from the left border
    // (rea-1c/evidence/real_ent2_list.png: text starts at x1523 in a box at x1520).
    text(
        p,
        r.left() + 3.0,
        r.top() + 5.0,
        "Поиск (Ctrl+F)",
        13.0,
        egui::Color32::GRAY,
    );
}

/// Search box in the yellow title bar.
pub fn searchbox_title(p: &egui::Painter, r: egui::Rect) {
    p.rect_filled(r, 0.0, TITLE_SEARCH_FILL);
    p.rect_stroke(
        r,
        0.0,
        egui::Stroke::new(1.0, TITLE_SEARCH_BORDER),
        egui::StrokeKind::Inside,
    );
    text(p, r.left() + 6.0, r.top() + 4.0, "⌕", 12.0, egui::Color32::BLACK);
    // Measured in real 1C: the magnifier sits 6..12px from the border and the
    // placeholder starts 14px from it (real_live_home.png: box x1382, text x1396).
    text(
        p,
        r.left() + 14.0,
        r.top() + 4.0,
        "Поиск Ctrl+Shift+F",
        12.0,
        TITLE_SEARCH_PH,
    );
}

/// Editable search field (docList command bar / docItem tabular toolbar):
/// placeholder #C8C8C8 when empty, black text otherwise, grey ✕ right after the
/// text. Returns the ✕ hit rect when it is drawn.
pub fn search_field(
    p: &egui::Painter,
    r: egui::Rect,
    query: &str,
    placeholder: &str,
) -> Option<egui::Rect> {
    p.rect_filled(r, 0.0, egui::Color32::WHITE);
    p.rect_stroke(
        r,
        0.0,
        egui::Stroke::new(1.0, BTN_BORDER_A0),
        egui::StrokeKind::Inside,
    );
    let ty = r.top() + 5.0;
    if query.is_empty() {
        text(
            p,
            r.left() + 8.0,
            ty,
            placeholder,
            13.0,
            egui::Color32::from_rgb(0xC8, 0xC8, 0xC8),
        );
        return None;
    }
    text(p, r.left() + 8.0, ty, query, 13.0, egui::Color32::BLACK);
    let galley = p.layout_no_wrap(
        query.to_string(),
        egui::FontId::proportional(13.0),
        egui::Color32::BLACK,
    );
    let cx = r.left() + 8.0 + galley.size().x + 4.0;
    let clear = egui::Rect::from_min_size(egui::pos2(cx - 2.0, r.top() + 5.0), egui::vec2(16.0, 16.0));
    p.text(
        clear.center(),
        egui::Align2::CENTER_CENTER,
        "✕",
        egui::FontId::proportional(10.0),
        egui::Color32::from_rgb(0xA0, 0xA0, 0xA0),
    );
    Some(clear)
}

/// Form header line: back/forward arrows, favorite star, title, link, menu, close.
/// Glyph offsets are relative to the form's left edge and were re-measured on
/// the real 1C at 1920x1080 (real_doc_list.png, y=175): back 12, forward 48,
/// star 88, title 122 (the form itself is inset 12px from the window edge).
pub fn form_header(p: &egui::Painter, x: f32, top: f32, w: f32, title: &str) {
    text(p, x + 12.0, top + 14.0, "←", 14.0, egui::Color32::BLACK);
    text(p, x + 48.0, top + 14.0, "→", 14.0, egui::Color32::GRAY);
    text(p, x + 88.0, top + 12.0, "☆", 16.0, egui::Color32::BLACK);
    p.text(
        egui::pos2(x + 122.0, top + 10.0),
        egui::Align2::LEFT_TOP,
        title,
        egui::FontId::proportional(20.0),
        egui::Color32::BLACK,
    );
    text(p, x + w - 52.0, top + 12.0, "🔗", 13.0, egui::Color32::BLACK);
    text(p, x + w - 30.0, top + 12.0, "⋮", 14.0, egui::Color32::BLACK);
    text(p, x + w - 16.0, top + 12.0, "✕", 13.0, egui::Color32::BLACK);
}
