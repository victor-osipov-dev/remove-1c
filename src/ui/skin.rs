//! Measured 1C:Enterprise 8.3 skin constants (colors and key metrics).
//! Every value here comes from live measurements recorded in `rea-1c/REPORT.md`;
//! the legacy egui screens used to declare them inline in `bin/gui.rs`.

use eframe::egui::Color32;

// ---- Shell / forms ----------------------------------------------------------
pub const TITLE_FILL: Color32 = Color32::from_rgb(0xFB, 0xED, 0x9E);
pub const TITLE_BORDER: Color32 = Color32::from_rgb(0xC8, 0xBA, 0x6B);
pub const BAND_FILL: Color32 = Color32::from_rgb(0xFF, 0xFF, 0xD9);
pub const SECT_BORDER: Color32 = Color32::from_rgb(0xBC, 0xAE, 0x5F);
pub const BTN_BORDER: Color32 = Color32::from_rgb(0xB2, 0xB2, 0xB2);
pub const BTN_BORDER_A0: Color32 = Color32::from_rgb(0xA0, 0xA0, 0xA0);
/// Secondary (white/grey) button fill and label, measured on the item forms
/// (`real_doc_list.png`, `real_doc_opened.png`): fill `#F6F6F6`, text `#4D4D4D`.
pub const BTN_FILL: Color32 = Color32::from_rgb(0xF6, 0xF6, 0xF6);
pub const BTN_TEXT: Color32 = Color32::from_rgb(0x4D, 0x4D, 0x4D);
pub const PRIMARY_YELLOW: Color32 = Color32::from_rgb(0xFE, 0xE2, 0x16);
pub const PRIMARY_BORDER: Color32 = Color32::from_rgb(0xCC, 0xAA, 0x00);
/// Primary (yellow) button gradient top/middle/bottom and its dark border,
/// measured on the item forms: `#FFE83A -> #FCE41E -> #EDD100`, border `#776900`.
pub const PRIMARY_GRAD_TOP: Color32 = Color32::from_rgb(0xFF, 0xE8, 0x3A);
pub const PRIMARY_GRAD_MID: Color32 = Color32::from_rgb(0xFC, 0xE4, 0x1E);
pub const PRIMARY_GRAD_BOT: Color32 = Color32::from_rgb(0xED, 0xD1, 0x00);
pub const PRIMARY_BORDER_DARK: Color32 = Color32::from_rgb(0x77, 0x69, 0x00);
pub const HDR_FILL: Color32 = Color32::from_rgb(0xF2, 0xF2, 0xF2);
pub const SEL_DATE: Color32 = Color32::from_rgb(0xFD, 0xE6, 0x8F);
pub const SEL_FILL: Color32 = Color32::from_rgb(0xFE, 0xF2, 0xC7);
pub const FOCUS_YELLOW: Color32 = Color32::from_rgb(0xFA, 0xCC, 0x1F);
pub const GREEN: Color32 = Color32::from_rgb(0x2E, 0x9D, 0x3B);
pub const TITLE_SEARCH_FILL: Color32 = Color32::from_rgb(253, 247, 215);
pub const TITLE_SEARCH_BORDER: Color32 = Color32::from_rgb(171, 167, 148);
pub const TITLE_SEARCH_PH: Color32 = Color32::from_rgb(0x7A, 0x7A, 0x7A);

// Date-picker calendar popup (measured live in 1C by VM agent-a).
pub const CAL_BORDER: Color32 = Color32::from_rgb(0xDE, 0xDE, 0xDE);
pub const CAL_SEL_FILL: Color32 = Color32::from_rgb(0x60, 0x60, 0x60);
pub const CAL_TEXT: Color32 = Color32::from_rgb(0x4D, 0x4D, 0x4D);
pub const CAL_ADJ: Color32 = Color32::from_rgb(0xA6, 0xA6, 0xA6);
pub const CAL_WEEKEND: Color32 = Color32::from_rgb(0xFF, 0x4A, 0x00);
pub const CAL_TODAY: Color32 = Color32::from_rgb(0x00, 0x96, 0x46);
pub const CAL_LINK: Color32 = Color32::from_rgb(0x46, 0x97, 0xE2);
pub const CAL_HALO: Color32 = Color32::from_rgb(0xE6, 0xE6, 0xE6);
pub const CAL_YEAR_BORDER: Color32 = Color32::from_rgb(0x8A, 0x8A, 0x8A);
pub const CAL_YEAR_FRAME: Color32 = Color32::from_rgb(0xFF, 0xD7, 0x5C);

// Shell heights (relative coordinates inside the client area).
pub const TITLE_H: f32 = 30.0;
pub const SECTIONS_H: f32 = 68.0;
pub const BAND_H: f32 = 54.0;
pub const CONTENT_Y: f32 = TITLE_H + SECTIONS_H + BAND_H; // 152

// ---- "Еще" dropdown menus (measured live in 1C by VM agent-b) --------------
pub const MENU_ROW_H: f32 = 29.0;
pub const MENU_SEP_H: f32 = 11.0; // ~5px white gap, 1px line, ~5px white gap
pub const MENU_STRIP_H: f32 = 14.0; // scroll-arrow strip when content overflows
pub const MENU_BORDER: Color32 = Color32::from_rgb(0xA0, 0xA0, 0xA0);
pub const MENU_SEP: Color32 = Color32::from_rgb(0xD9, 0xD5, 0xC2);
pub const MENU_HINT: Color32 = Color32::from_rgb(0x6D, 0x6D, 0x6D);
pub const MENU_DISABLED: Color32 = Color32::from_rgb(0xA0, 0xA0, 0xA0);
pub const MENU_STRIP: Color32 = Color32::from_rgb(0xEE, 0xEE, 0xEE);
