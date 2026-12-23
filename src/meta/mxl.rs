//! Spreadsheet template (макет, `MOXCEL` / MXL) decoding and rendering.
//!
//! A real MXL resource decoded from a `CONFIG` file store starts with a short
//! `MOXCEL` binary prefix followed by a UTF-8 BOM and the same V8 JSON-like
//! text used by other 1C metadata. The root value is a flat structure:
//!
//! * document settings (version, locale, page size, ...);
//! * a flat stream of *row records*: three integers `(row, flags, count)`
//!   followed by `count` `(column, cell)` pairs (empty rows have `count = 0`
//!   and no pairs);
//! * a list of named areas `{count, name, spec, name, spec, ...}`, where the
//!   spec references a row range (and optionally a column range);
//! * immediately before the area list three range lists; the first one is the
//!   list of merged cells `{count, {col1, row1, col2, row2, flags}, ...}`
//!   (the other two encode row/column groups and are kept opaque);
//! * trailing tables: a bitmask-encoded cell format table (format index `f`
//!   in a cell refers to record `f - 1`; index `0` is the default format),
//!   the font table, number-format patterns, a colour palette and the
//!   default page/border settings.
//!
//! A cell is a list `{type, format_index, value, ...}`. Types observed in real
//! configurations (UATPro 2.2):
//!
//! * `0` — empty cell (`{0, format}`);
//! * `2` — literal number or boolean (`{"N", 12}`, `{"B", 0}`);
//! * `4` / `28` — field / data-path cell;
//! * `8` — plain single-language string;
//! * `16` — localized string(s) `{1, n, {"ru", "..."}, ...}` (the common form
//!   used by printed forms, including `[Параметр]` placeholders);
//! * `20` — parameter / choice cell with a localized presentation;
//! * `24` — template parameter cell (`"ИмяПараметра"` + default presentation);
//! * `48` / `56` — active field / lookup cell with a localized title;
//! * `64` — picture.
//!
//! Format records are a bitmask followed by one integer per set bit (in
//! ascending bit order). Observed fields (real УАТ 2.2.31.1 data):
//!
//! * bit 0 — font index in the font table;
//! * bits 1..4 — left/top/right/bottom border (0 = none, >0 = line thickness);
//! * bit 5 — border colour index in the palette;
//! * bit 6 — row height in 0.1 mm;
//! * bit 7 — column width in 0.1 mm;
//! * bit 8 — horizontal alignment (`0` left, `2` centre, `4` right, `5`
//!   justify, `6` auto);
//! * bit 9 — vertical alignment (`0` top, `8` centre, `24` bottom);
//! * bit 10 — text colour index in the palette;
//! * bit 11 — background colour index in the palette;
//! * bit 23 — number-format pattern index;
//! * remaining bits (12..43) are preserved raw; their semantics are not
//!   fully proven and are not rendered.
//!
//! Palette entries are `{3, kind, [args]}`: `kind = 0` is an RGB/COLORREF
//! colour (`R = v & 0xFF, G = (v >> 8) & 0xFF, B = (v >> 16) & 0xFF`),
//! `kind = 2` is a 1C palette index, `kind = 3` is a theme/system colour
//! (optionally with a style GUID). Explicit RGB colours are resolved by
//! [`MxlColor::rgb`]; palette/theme colours additionally resolve through
//! [`MxlColor::resolved_rgb`] for the small *modeled* subset documented there
//! (default theme text/background and a legacy 16-colour palette). Unknown
//! indices stay `None` rather than being guessed.
//!
//! Number-format patterns are stored as structured records such as
//! `{"Pattern", {"N", 17, 2, 0}}` (observed in real accounting templates)
//! plus `S` (text) and `D` (date) descriptors. [`MxlNumberFormat`] decodes
//! them; structured `N` patterns apply fixed fractional digits, Russian
//! decimal comma, an optional modeled grouping flag and a negative sign.
//! Excel-like mask strings (`#,##0.00`, `0.00%`, `0000`, `0.00" ₽"`,
//! `#,##0.00;(#,##0.00)`) are supported as a documented fallback for
//! percent/currency/leading-zero formats; those masks were not observed in
//! the local real templates and are modeled from common spreadsheet syntax.
//!
//! Picture cells (type 4/64) carry no embedded image bytes in the decoded
//! `MOXCEL` text: real cells are `{64, format}` references and type 4 cells
//! keep an optional literal alternative text. Rendering shows the alternative
//! text when present, otherwise the explicit [`PICTURE_PLACEHOLDER`] marker.
//!
//! The decoder is intentionally tolerant: unknown cell types, unknown format
//! bits and malformed trailing tables are skipped rather than causing panics,
//! while non-MOXCEL or malformed payloads return a readable error. All
//! decoded tables and counts are bounded.

use crate::meta::loader::{parse_v8_json, V8Value};
use crate::report::{escape_html, ReportTable};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::Deref;
use std::sync::{Arc, OnceLock};

/// Parameter values for template rendering (name -> presentation string).
pub type MxlParams = BTreeMap<String, String>;

/// Maximum number of format records accepted from a template.
const MAX_FORMATS: usize = 100_000;
/// Maximum number of fonts accepted from a template.
const MAX_FONTS: usize = 10_000;
/// Maximum number of palette entries accepted from a template.
const MAX_COLORS: usize = 10_000;
/// Maximum number of number-format patterns accepted from a template.
const MAX_PATTERNS: usize = 10_000;
/// Maximum number of cells accepted from a template.
const MAX_CELLS: usize = 2_000_000;
/// Maximum number of rendered columns in an HTML table.
const MAX_HTML_COLS: usize = 2_000;
/// Maximum number of rendered cells in an HTML table.
const MAX_HTML_CELLS: usize = 2_000_000;

/// Placeholder rendered for picture cells that carry no literal alternative
/// text or embedded image in the decoded template.
pub const PICTURE_PLACEHOLDER: &str = "[Рисунок]";

/// Reference-counted, cheaply cloneable template string (W27-13).
///
/// Shared by repeated cell texts inside one template so equal strings point
/// to the same allocation; the empty string uses one shared instance. It
/// derefs to `&str`, so existing read paths keep working unchanged.
#[derive(Clone)]
pub struct MxlString(Arc<str>);

impl MxlString {
    fn empty_arc() -> Arc<str> {
        static EMPTY: OnceLock<Arc<str>> = OnceLock::new();
        EMPTY.get_or_init(|| Arc::from("")).clone()
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// True when both values point to the same shared allocation.
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Default for MxlString {
    fn default() -> Self {
        Self(Self::empty_arc())
    }
}

impl From<&str> for MxlString {
    fn from(s: &str) -> Self {
        if s.is_empty() {
            Self::default()
        } else {
            Self(Arc::from(s))
        }
    }
}

impl From<String> for MxlString {
    fn from(s: String) -> Self {
        if s.is_empty() {
            Self::default()
        } else {
            Self(Arc::from(s))
        }
    }
}

impl From<Arc<str>> for MxlString {
    fn from(s: Arc<str>) -> Self {
        if s.is_empty() {
            Self::default()
        } else {
            Self(s)
        }
    }
}

impl Deref for MxlString {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for MxlString {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl std::borrow::Borrow<str> for MxlString {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for MxlString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for MxlString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&*self.0, f)
    }
}

impl PartialEq for MxlString {
    fn eq(&self, other: &Self) -> bool {
        *self.0 == *other.0
    }
}
impl Eq for MxlString {}
impl PartialEq<str> for MxlString {
    fn eq(&self, other: &str) -> bool {
        &*self.0 == other
    }
}
impl PartialEq<&str> for MxlString {
    fn eq(&self, other: &&str) -> bool {
        &*self.0 == *other
    }
}
impl PartialEq<String> for MxlString {
    fn eq(&self, other: &String) -> bool {
        &*self.0 == other.as_str()
    }
}
impl PartialEq<MxlString> for str {
    fn eq(&self, other: &MxlString) -> bool {
        self == &*other.0
    }
}
impl PartialEq<MxlString> for &str {
    fn eq(&self, other: &MxlString) -> bool {
        *self == &*other.0
    }
}
impl PartialEq<MxlString> for String {
    fn eq(&self, other: &MxlString) -> bool {
        self.as_str() == &*other.0
    }
}
impl std::hash::Hash for MxlString {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}
impl PartialOrd for MxlString {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for MxlString {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (&*self.0).cmp(&*other.0)
    }
}

/// Per-template interning pool: equal strings share one `Arc<str>`.
struct StringPool {
    seen: std::collections::HashSet<MxlString>,
}

impl StringPool {
    fn new() -> Self {
        StringPool {
            seen: std::collections::HashSet::new(),
        }
    }

    fn intern(&mut self, s: String) -> MxlString {
        if s.is_empty() {
            return MxlString::default();
        }
        if let Some(existing) = self.seen.get(s.as_str()) {
            return existing.clone();
        }
        let out = MxlString::from(s);
        self.seen.insert(out.clone());
        out
    }
}

/// Compressed/raw MXL source used for lazy, memoized decoding (W27-13).
///
/// `raw` keeps the payload exactly as stored in the CONFIG resource (usually
/// raw DEFLATE of `MOXCEL...BOM...V8` text, or plain `MOXCEL` bytes for
/// synthetic/compressed-less resources). The expensive V8 text parse happens
/// on the first rendering/access call and is cached in `decoded`.
pub struct MxlSource {
    raw: Vec<u8>,
    compressed: bool,
    decoded: OnceLock<Option<Box<MxlTemplate>>>,
}

impl fmt::Debug for MxlSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MxlSource")
            .field("raw_len", &self.raw.len())
            .field("compressed", &self.compressed)
            .field("decoded", &self.decoded.get().map(|d| d.is_some()))
            .finish()
    }
}

impl MxlSource {
    fn decode(&self) -> Option<Box<MxlTemplate>> {
        if self.compressed {
            let inflated = crate::storage::deflate::inflate_raw(&self.raw).ok()?;
            parse_mxl(&inflated).ok().map(Box::new)
        } else {
            parse_mxl(&self.raw).ok().map(Box::new)
        }
    }
}

/// Shared empty template returned when a lazy source could not be decoded.
static EMPTY_MXL: MxlTemplate = MxlTemplate {
    areas: Vec::new(),
    rows: Vec::new(),
    formats: Vec::new(),
    fonts: Vec::new(),
    colors: Vec::new(),
    number_formats: Vec::new(),
    merges: Vec::new(),
    column_widths: BTreeMap::new(),
    row_heights: BTreeMap::new(),
    lazy: None,
};

/// A decoded spreadsheet template.
///
/// Templates loaded from a real configuration are created in a compact lazy
/// form (`lazy = Some(...)`): the public decoded collections stay empty until
/// [`MxlTemplate::decoded`] (called automatically by all rendering/lookup
/// methods) parses and memoizes the payload. Templates built by
/// [`parse_mxl`]/[`parse_mxl_text`] or constructed manually have `lazy = None`
/// and are eagerly populated as before.
#[derive(Debug, Clone, Default)]
pub struct MxlTemplate {
    pub areas: Vec<MxlArea>,
    pub rows: Vec<MxlRow>,
    /// Cell format table; a cell format index `f >= 1` refers to
    /// `formats[f - 1]`. Index `0` means the default format.
    pub formats: Vec<MxlFormat>,
    /// Font table referenced by format bit 0.
    pub fonts: Vec<MxlFont>,
    /// Colour palette referenced by format bits 5 (border), 10 (text) and
    /// 11 (background).
    pub colors: Vec<MxlColor>,
    /// Number-format patterns (bit 23 indexes this table), kept as decoded
    /// descriptors (`N:...`, `S:...`, `D:...`, or mask strings) and parsed on
    /// demand into [`MxlNumberFormat`] when formatting cells.
    pub number_formats: Vec<String>,
    /// Merged cell ranges (from the merge list before the named areas).
    pub merges: Vec<MergedRange>,
    /// Column widths in 0.1 mm recovered from cell formats (mode per column).
    pub column_widths: BTreeMap<usize, i64>,
    /// Row heights in 0.1 mm recovered from cell formats (mode per row).
    pub row_heights: BTreeMap<usize, i64>,
    /// Optional compressed/raw source for lazy decoding; `None` for eagerly
    /// decoded templates (including all templates built by `parse_mxl*`).
    pub lazy: Option<Arc<MxlSource>>,
}

impl PartialEq for MxlTemplate {
    fn eq(&self, other: &Self) -> bool {
        let a = self.decoded();
        let b = other.decoded();
        a.areas == b.areas
            && a.rows == b.rows
            && a.formats == b.formats
            && a.fonts == b.fonts
            && a.colors == b.colors
            && a.number_formats == b.number_formats
            && a.merges == b.merges
            && a.column_widths == b.column_widths
            && a.row_heights == b.row_heights
    }
}

/// A named area (область макета): an inclusive range of rows and/or columns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MxlArea {
    pub name: String,
    /// Inclusive first row coordinate (0-based).
    pub row_start: usize,
    /// Inclusive last row coordinate (0-based). `usize::MAX` means "to the
    /// last row of the template".
    pub row_end: usize,
    pub col_start: Option<usize>,
    pub col_end: Option<usize>,
}

/// One serialized row record.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MxlRow {
    /// Row coordinate stored in the template (0-based).
    pub index: usize,
    pub cells: Vec<MxlCell>,
}

/// The kind of a spreadsheet cell, derived from the numeric cell type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MxlCellKind {
    Empty,
    Text,
    Number,
    Boolean,
    Parameter,
    Field,
    Picture,
    Other,
}

/// One cell of a spreadsheet template.
///
/// Compacted in W27-13: text and parameter share repeated strings via
/// [`MxlString`], column/format indexes use `u32`, and the rare raw number is
/// boxed (`Option<Box<f64>>`), shrinking the cell from 88 to 56 bytes while
/// keeping the same field names and semantics.
#[derive(Debug, Clone, PartialEq)]
pub struct MxlCell {
    /// Column index (0-based).
    pub col: u32,
    /// Presentation text; parameter placeholders stay as `[ИмяПараметра]`.
    pub text: MxlString,
    pub kind: MxlCellKind,
    /// Format record index referenced by the cell (`0` = default).
    pub format: u32,
    /// Parameter name for `Parameter` cells (type 24/20), if any.
    pub parameter: Option<MxlString>,
    /// Raw numeric value for literal number cells (type 2 `{"N", v}`); used
    /// when applying the cell's number-format pattern during rendering.
    pub number: Option<Box<f64>>,
}

impl MxlCell {
    /// Parameter names referenced by this cell (`[Имя]` placeholders and the
    /// explicit parameter cell name).
    pub fn parameters(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(p) = &self.parameter {
            if !p.trim().is_empty() {
                out.push(p.trim().to_string());
            }
        }
        for name in extract_parameters(&self.text) {
            if !out.iter().any(|x| x.to_lowercase() == name.to_lowercase()) {
                out.push(name);
            }
        }
        out
    }

    /// Renders the cell presentation substituting `params`.
    pub fn render(&self, params: &MxlParams) -> String {
        if self.kind == MxlCellKind::Picture && self.text.trim().is_empty() {
            return PICTURE_PLACEHOLDER.to_string();
        }
        if let Some(p) = &self.parameter {
            if let Some(value) = lookup_param(params, p.as_str()) {
                return value.to_string();
            }
        }
        substitute_parameters(&self.text, params)
    }
}

/// One decoded font record: `{7, 0, 575, size*10, 0, 0, 0, weight,
/// italic, underline, strikeout, 0..., name, 1, 100}`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MxlFont {
    pub name: String,
    /// Font size in tenths of a point (e.g. `90` = 9 pt).
    pub size_tenths: i64,
    /// Font weight (400 normal, 700 bold).
    pub weight: i64,
    pub italic: bool,
    pub underline: bool,
    pub strikeout: bool,
}

impl MxlFont {
    /// Font size in points.
    pub fn size_pt(&self) -> f64 {
        self.size_tenths as f64 / 10.0
    }

    pub fn bold(&self) -> bool {
        self.weight >= 600
    }
}

/// One entry of the template colour palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MxlColor {
    /// Explicit colour (byte order decoded from 1C's COLORREF-like integer).
    Rgb(u8, u8, u8),
    /// Fixed 1C palette index (not resolved to RGB here).
    Palette(i64),
    /// Theme/system colour code with optional style GUID.
    Theme(i64, Option<String>),
    /// Unrecognised palette entry shape (kept raw).
    Unknown(Vec<i64>),
}

impl MxlColor {
    /// Explicit RGB value, if the entry is a concrete colour.
    pub fn rgb(&self) -> Option<[u8; 3]> {
        match self {
            MxlColor::Rgb(r, g, b) => Some([*r, *g, *b]),
            _ => None,
        }
    }

    /// RGB value including the *modeled* standard palette/theme subset.
    ///
    /// Unlike [`Self::rgb`] (explicit RGB entries only, kept for backwards
    /// compatibility), this also resolves:
    /// * old-style fixed palette indices `0..=15` via
    ///   [`modeled_palette_rgb`];
    /// * theme codes `-1` (default text, black) and `-3` (default background,
    ///   white) — the two default theme entries observed first in real
    ///   accounting palette tables.
    ///
    /// Everything else, including style GUID references and palette indices
    /// `>= 16` (real templates use e.g. `119`, `128`, `143`), stays `None`.
    pub fn resolved_rgb(&self) -> Option<[u8; 3]> {
        match self {
            MxlColor::Rgb(r, g, b) => Some([*r, *g, *b]),
            MxlColor::Palette(index) => modeled_palette_rgb(*index),
            MxlColor::Theme(code, _) => match *code {
                -1 => Some([0, 0, 0]),
                -3 => Some([255, 255, 255]),
                _ => None,
            },
            MxlColor::Unknown(_) => None,
        }
    }

    /// CSS colour string for concrete RGB colours.
    pub fn css(&self) -> Option<String> {
        self.rgb().map(|[r, g, b]| format!("#{:02x}{:02x}{:02x}", r, g, b))
    }

    /// CSS colour string including the modeled palette/theme subset.
    pub fn resolved_css(&self) -> Option<String> {
        self.resolved_rgb()
            .map(|[r, g, b]| format!("#{:02x}{:02x}{:02x}", r, g, b))
    }
}

/// Modeled legacy 16-colour palette for `MxlColor::Palette(0..=15)`.
///
/// The full 1C palette table (indices up to 143 are referenced by real
/// templates) is not stored in `MOXCEL` resources and was not available
/// locally, so only this documented small subset is resolved; higher indices
/// return `None` and stay safe/unresolved. Values are inferred from the
/// classic 16-colour RGB ordering (black, white, dark/bright primaries,
/// grey), not verified against the platform.
pub fn modeled_palette_rgb(index: i64) -> Option<[u8; 3]> {
    Some(match index {
        0 => [0, 0, 0],
        1 => [255, 255, 255],
        2 => [128, 0, 0],
        3 => [0, 128, 0],
        4 => [0, 0, 128],
        5 => [128, 128, 0],
        6 => [128, 0, 128],
        7 => [0, 128, 128],
        8 => [192, 192, 192],
        9 => [128, 128, 128],
        10 => [255, 0, 0],
        11 => [0, 255, 0],
        12 => [0, 0, 255],
        13 => [255, 255, 0],
        14 => [255, 0, 255],
        15 => [0, 255, 255],
        _ => return None,
    })
}

/// Horizontal alignment decoded from format bit 8.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MxlHAlign {
    Left,
    Center,
    Right,
    Justify,
}

impl MxlHAlign {
    pub fn from_raw(value: i64) -> Option<Self> {
        match value {
            0 => Some(Self::Left),
            2 => Some(Self::Center),
            4 => Some(Self::Right),
            5 => Some(Self::Justify),
            _ => None,
        }
    }

    pub fn css(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
            Self::Justify => "justify",
        }
    }
}

/// Vertical alignment decoded from format bit 9.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MxlVAlign {
    Top,
    Center,
    Bottom,
}

impl MxlVAlign {
    pub fn from_raw(value: i64) -> Option<Self> {
        match value {
            0 => Some(Self::Top),
            8 => Some(Self::Center),
            24 => Some(Self::Bottom),
            _ => None,
        }
    }

    pub fn css(self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Center => "middle",
            Self::Bottom => "bottom",
        }
    }
}

/// One decoded format record (bitmask properties), compacted to 136 bytes
/// (from 240) by using 32-bit indexes/values for the small decoded fields.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MxlFormat {
    pub mask: u64,
    /// All present `(bit, value)` pairs in ascending bit order.
    pub values: Vec<(u8, i64)>,
    /// Bit 0: font index.
    pub font: Option<u32>,
    /// Bits 1..4: border thickness/style per side.
    pub border_left: Option<i32>,
    pub border_top: Option<i32>,
    pub border_right: Option<i32>,
    pub border_bottom: Option<i32>,
    /// Bit 5: border colour palette index.
    pub border_color: Option<u32>,
    /// Bit 6: row height in 0.1 mm.
    pub row_height: Option<i32>,
    /// Bit 7: column width in 0.1 mm.
    pub column_width: Option<i32>,
    /// Bit 8: horizontal alignment (raw enum value).
    pub horizontal: Option<i32>,
    /// Bit 9: vertical alignment (raw enum value).
    pub vertical: Option<i32>,
    /// Bit 10: text colour palette index.
    pub text_color: Option<u32>,
    /// Bit 11: background colour palette index.
    pub background: Option<u32>,
    /// Bit 23: number-format pattern index.
    pub number_format: Option<u32>,
}

impl MxlFormat {
    /// Raw value of an arbitrary format bit.
    pub fn raw(&self, bit: u8) -> Option<i64> {
        self.values
            .iter()
            .find(|(b, _)| *b == bit)
            .map(|(_, v)| *v)
    }
}

/// A merged cell range (inclusive coordinates, 0-based).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MergedRange {
    pub col_start: usize,
    pub row_start: usize,
    pub col_end: usize,
    pub row_end: usize,
    /// Raw merge flags from the template (`0`, `1`, `2` observed).
    pub flags: i64,
}

impl MergedRange {
    pub fn contains(&self, row: usize, col: usize) -> bool {
        row >= self.row_start
            && row <= self.row_end
            && col >= self.col_start
            && col <= self.col_end
    }

    pub fn row_span(&self) -> usize {
        self.row_end.saturating_sub(self.row_start) + 1
    }

    pub fn col_span(&self) -> usize {
        self.col_end.saturating_sub(self.col_start) + 1
    }
}

/// Resolved style of a cell (font/colours/borders/alignment).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MxlCellStyle {
    pub font_index: Option<usize>,
    pub font_name: Option<String>,
    /// Font size in tenths of a point.
    pub font_size_tenths: i64,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikeout: bool,
    pub text_color: Option<[u8; 3]>,
    pub background: Option<[u8; 3]>,
    pub border_left: bool,
    pub border_top: bool,
    pub border_right: bool,
    pub border_bottom: bool,
    pub border_color: Option<[u8; 3]>,
    pub horizontal: Option<MxlHAlign>,
    pub vertical: Option<MxlVAlign>,
    pub number_format: Option<usize>,
    pub row_height: Option<i64>,
    pub column_width: Option<i64>,
}

impl MxlCellStyle {
    /// Inline CSS for this style (empty string if nothing is resolved).
    pub fn css(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(name) = self.font_name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
            parts.push(format!("font-family:{}", css_font_family(name)));
        }
        if self.font_size_tenths > 0 {
            parts.push(format!("font-size:{}pt", fmt_mm(self.font_size_tenths)));
        }
        if self.bold {
            parts.push("font-weight:700".to_string());
        }
        if self.italic {
            parts.push("font-style:italic".to_string());
        }
        if self.underline || self.strikeout {
            let mut deco: Vec<&str> = Vec::new();
            if self.underline {
                deco.push("underline");
            }
            if self.strikeout {
                deco.push("line-through");
            }
            parts.push(format!("text-decoration:{}", deco.join(" ")));
        }
        if let Some([r, g, b]) = self.text_color {
            parts.push(format!("color:#{:02x}{:02x}{:02x}", r, g, b));
        }
        if let Some([r, g, b]) = self.background {
            parts.push(format!("background-color:#{:02x}{:02x}{:02x}", r, g, b));
        }
        if let Some(h) = self.horizontal {
            parts.push(format!("text-align:{}", h.css()));
        }
        if let Some(v) = self.vertical {
            parts.push(format!("vertical-align:{}", v.css()));
        }
        let [br, bg, bb] = self.border_color.unwrap_or([0, 0, 0]);
        let border_css = format!("1px solid #{:02x}{:02x}{:02x}", br, bg, bb);
        if self.border_left {
            parts.push(format!("border-left:{}", border_css));
        }
        if self.border_top {
            parts.push(format!("border-top:{}", border_css));
        }
        if self.border_right {
            parts.push(format!("border-right:{}", border_css));
        }
        if self.border_bottom {
            parts.push(format!("border-bottom:{}", border_css));
        }
        parts.join(";")
    }
}

/// Decoded number-format pattern from the MXL pattern table (format bit 23).
///
/// Observed real MXL patterns (AccBase 3.0.67.54) use structured records
/// `["Pattern", {"N", digits, precision, flag}]`, `{"S", len, flag}` and
/// `{"D", "D"}`. The fourth `N` field is `0` or `1` in real data; it is
/// modeled here as a grouping flag (`1` = separate thousands with spaces).
/// The `digits` value is kept as decoded metadata (total digit capacity) and
/// is not used to truncate values. Excel-like mask strings are parsed as a
/// documented modeled fallback for percent/currency/leading-zero formats.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MxlNumberFormat {
    /// Structured `["N", digits, precision, flag]`.
    Number {
        digits: u32,
        /// Fixed fractional digits (`None` for bare `["N"]` = general).
        precision: Option<u32>,
        /// Fourth raw field; modeled as grouping flag when non-zero.
        flag: u32,
    },
    /// Structured `["S", length, flag]` text pattern (no numeric formatting).
    Text { length: Option<u32>, flag: u32 },
    /// Structured `["D", ...]` date pattern (kept decoded, not applied here).
    Date(String),
    /// Excel-like mask fallback (`#,##0.00`, `0.00%`, `0000`, ...).
    Mask(String),
    /// Unrecognised descriptor preserved as text.
    Unknown(String),
}

impl MxlNumberFormat {
    /// Parses the descriptor produced by [`pattern_desc`] / stored in
    /// [`MxlTemplate::number_formats`].
    pub fn parse(desc: &str) -> Self {
        let desc = desc.trim();
        if desc.is_empty() {
            return MxlNumberFormat::Unknown(String::new());
        }
        let parts: Vec<&str> = desc.split(':').map(str::trim).collect();
        match parts[0] {
            "N" => {
                if parts.len() == 1 {
                    return MxlNumberFormat::Number {
                        digits: 0,
                        precision: None,
                        flag: 0,
                    };
                }
                let Some(digits) = parts.get(1).and_then(|s| s.parse::<u32>().ok()) else {
                    return MxlNumberFormat::Unknown(desc.to_string());
                };
                let precision = match parts.get(2) {
                    Some(token) => match token.parse::<u32>() {
                        Ok(p) => Some(p.min(18)),
                        Err(_) => return MxlNumberFormat::Unknown(desc.to_string()),
                    },
                    None => None,
                };
                let flag = parts.get(3).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
                MxlNumberFormat::Number {
                    digits: digits.min(10_000),
                    precision,
                    flag,
                }
            }
            "S" => {
                let length = parts.get(1).and_then(|s| s.parse::<u32>().ok());
                let flag = parts.get(2).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
                MxlNumberFormat::Text { length, flag }
            }
            "D" => {
                let rest = if parts.len() > 1 {
                    parts[1..].join(":")
                } else {
                    String::new()
                };
                MxlNumberFormat::Date(rest)
            }
            _ => {
                if desc.chars().any(|c| c == '0' || c == '#') {
                    MxlNumberFormat::Mask(desc.to_string())
                } else {
                    MxlNumberFormat::Unknown(desc.to_string())
                }
            }
        }
    }

    /// Whether this pattern formats numeric values.
    pub fn is_numeric(&self) -> bool {
        matches!(self, MxlNumberFormat::Number { .. } | MxlNumberFormat::Mask(_))
    }

    /// Formats `value` using this pattern, or `None` when the pattern is not a
    /// numeric pattern / cannot be applied safely.
    pub fn format_number(&self, value: f64) -> Option<String> {
        if !value.is_finite() {
            return None;
        }
        match self {
            MxlNumberFormat::Number {
                digits,
                precision,
                flag,
            } => format_structured_number(*digits, *precision, *flag, value),
            MxlNumberFormat::Mask(mask) => format_mask_pattern(mask, value),
            _ => None,
        }
    }
}

fn format_structured_number(
    digits: u32,
    precision: Option<u32>,
    flag: u32,
    value: f64,
) -> Option<String> {
    let abs = value.abs();
    let negative = value.is_sign_negative() && abs != 0.0;
    let _ = digits;
    let grouping = flag != 0;
    let mut out = match precision {
        Some(p) => {
            let p = p.min(18) as usize;
            let raw = format!("{:.*}", p, abs);
            let (int_part, frac_part) = match raw.split_once('.') {
                Some((int_part, frac_part)) => (int_part.to_string(), frac_part.to_string()),
                None => (raw, String::new()),
            };
            let mut out = if grouping {
                group_thousands(&int_part)
            } else {
                int_part
            };
            if p > 0 {
                out.push(',');
                out.push_str(&frac_part);
            }
            out
        }
        None => {
            let raw = format_number(abs);
            let (int_part, frac_part) = match raw.split_once('.') {
                Some((int_part, frac_part)) => (int_part.to_string(), Some(frac_part.to_string())),
                None => (raw, None),
            };
            let int_part = if grouping {
                group_thousands(&int_part)
            } else {
                int_part
            };
            let mut out = int_part;
            if let Some(frac_part) = frac_part {
                out.push(',');
                out.push_str(&frac_part);
            }
            out
        }
    };
    if negative {
        out.insert(0, '-');
    }
    Some(out)
}

fn group_thousands(digits: &str) -> String {
    if digits.len() <= 3 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return digits.to_string();
    }
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    let first = digits.len() % 3;
    let mut pos = 0usize;
    if first > 0 {
        out.push_str(&digits[..first]);
        pos = first;
    }
    while pos < digits.len() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&digits[pos..pos + 3]);
        pos += 3;
    }
    out
}

#[derive(Debug, Clone)]
enum MaskTok {
    Literal(String),
    Placeholder(char),
    Decimal,
    Grouping,
    Percent,
}

fn push_mask_literal(out: &mut Vec<MaskTok>, ch: char) {
    if let Some(MaskTok::Literal(text)) = out.last_mut() {
        text.push(ch);
    } else {
        out.push(MaskTok::Literal(ch.to_string()));
    }
}

fn split_mask_sections(pattern: &str) -> Vec<String> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' {
            cur.push(c);
            i += 1;
            if i < chars.len() {
                cur.push(chars[i]);
                i += 1;
            }
            continue;
        }
        if c == '"' {
            in_quotes = !in_quotes;
            cur.push(c);
            i += 1;
            continue;
        }
        if c == ';' && !in_quotes {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
        i += 1;
    }
    out.push(cur);
    out
}

fn tokenize_mask(section: &str) -> Vec<MaskTok> {
    let chars: Vec<char> = section.chars().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\\' => {
                i += 1;
                if i < chars.len() {
                    push_mask_literal(&mut out, chars[i]);
                    i += 1;
                }
            }
            '"' => {
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    push_mask_literal(&mut out, chars[i]);
                    i += 1;
                }
                if i < chars.len() {
                    i += 1;
                }
            }
            '_' => {
                i += 1;
                if i < chars.len() {
                    push_mask_literal(&mut out, ' ');
                    i += 1;
                }
            }
            '*' => {
                i += 1;
                if i < chars.len() {
                    i += 1;
                }
            }
            '[' => {
                let start = i + 1;
                let mut end = start;
                while end < chars.len() && chars[end] != ']' {
                    end += 1;
                }
                let content: String = chars[start..end.min(chars.len())].iter().collect();
                if let Some(rest) = content.strip_prefix('$') {
                    let symbol = rest.split('-').next().unwrap_or("");
                    for ch in symbol.chars() {
                        push_mask_literal(&mut out, ch);
                    }
                }
                i = if end < chars.len() { end + 1 } else { end };
            }
            '0' | '#' | '?' => {
                out.push(MaskTok::Placeholder(if c == '0' { '0' } else { '#' }));
                i += 1;
            }
            '.' => {
                out.push(MaskTok::Decimal);
                i += 1;
            }
            ',' => {
                out.push(MaskTok::Grouping);
                i += 1;
            }
            '%' => {
                out.push(MaskTok::Percent);
                i += 1;
            }
            other => {
                push_mask_literal(&mut out, other);
                i += 1;
            }
        }
    }
    out
}

/// Applies an Excel-like mask (`#,##0.00`, `0.00%`, `0000`, `0.00" ₽"`,
/// sections `positive;negative;zero`) with 1C Russian presentation
/// separators (comma decimal, space thousands). Returns `None` when the mask
/// has no digit placeholders.
fn format_mask_pattern(pattern: &str, value: f64) -> Option<String> {
    let sections = split_mask_sections(pattern);
    if sections.is_empty() || sections[0].trim().is_empty() {
        return None;
    }
    let negative = value.is_sign_negative() && value != 0.0;
    let mut explicit_negative = false;
    let mut section_index = 0usize;
    if negative && sections.len() >= 2 && !sections[1].trim().is_empty() {
        section_index = 1;
        explicit_negative = true;
    } else if value == 0.0 && sections.len() >= 3 && !sections[2].trim().is_empty() {
        section_index = 2;
    }
    let section = sections[section_index].as_str();
    let tokens = tokenize_mask(section);
    let Some(first) = tokens
        .iter()
        .position(|t| matches!(t, MaskTok::Placeholder(_)))
    else {
        if section_index == 0 {
            return None;
        }
        let literal: String = tokens
            .iter()
            .filter_map(|t| match t {
                MaskTok::Literal(text) => Some(text.as_str()),
                MaskTok::Percent => Some("%"),
                _ => None,
            })
            .collect();
        if literal.is_empty() {
            return None;
        }
        let mut out = literal;
        if negative && !explicit_negative {
            out.insert(0, '-');
        }
        return Some(out);
    };
    let last = tokens
        .iter()
        .rposition(|t| matches!(t, MaskTok::Placeholder(_)))?;
    let span_end = last + 1;
    let decimal_pos = tokens[first..span_end]
        .iter()
        .position(|t| matches!(t, MaskTok::Decimal))
        .map(|p| first + p);
    let mut int_placeholders = 0usize;
    let mut min_int_zeros = 0usize;
    let mut frac_placeholders = 0usize;
    let mut min_frac_zeros = 0usize;
    for (idx, tok) in tokens.iter().enumerate().take(span_end).skip(first) {
        if let MaskTok::Placeholder(ch) = tok {
            let after_decimal = decimal_pos.map(|d| idx > d).unwrap_or(false);
            if after_decimal {
                frac_placeholders += 1;
                if *ch == '0' {
                    min_frac_zeros += 1;
                }
            } else {
                int_placeholders += 1;
                if *ch == '0' {
                    min_int_zeros += 1;
                }
            }
        }
    }
    if int_placeholders == 0 && frac_placeholders == 0 {
        return None;
    }
    let grouping = tokens[first..span_end].iter().any(|t| match t {
        MaskTok::Grouping => true,
        MaskTok::Literal(text) => {
            !text.is_empty() && text.chars().all(|c| c.is_whitespace())
        }
        _ => false,
    });
    let percent_count = tokens
        .iter()
        .filter(|t| matches!(t, MaskTok::Percent))
        .count()
        .min(4);
    let mut scaled = value.abs();
    for _ in 0..percent_count {
        scaled *= 100.0;
    }
    let max_frac = frac_placeholders.min(10);
    let raw = format!("{:.*}", max_frac, scaled);
    let (int_raw, frac_raw) = match raw.split_once('.') {
        Some((int_part, frac_part)) => (int_part.to_string(), frac_part.to_string()),
        None => (raw, String::new()),
    };
    let mut int_part = int_raw;
    while int_part.len() < min_int_zeros {
        int_part.insert(0, '0');
    }
    if min_int_zeros == 0 && int_placeholders == 0 && int_part == "0" {
        int_part.clear();
    }
    if grouping {
        int_part = group_thousands(&int_part);
    }
    let mut frac = frac_raw;
    if frac_placeholders > 0 {
        while frac.len() > min_frac_zeros && frac.ends_with('0') {
            frac.pop();
        }
    } else {
        frac.clear();
    }
    let mut number = int_part;
    if !frac.is_empty() {
        number.push(',');
        number.push_str(&frac);
    }
    let mut out = String::new();
    let mut i = 0usize;
    while i < tokens.len() {
        if i == first {
            out.push_str(&number);
            i = span_end;
            continue;
        }
        match &tokens[i] {
            MaskTok::Literal(text) => out.push_str(text),
            MaskTok::Percent => out.push('%'),
            MaskTok::Placeholder(_) | MaskTok::Decimal | MaskTok::Grouping => {}
        }
        i += 1;
    }
    if negative && !explicit_negative {
        out.insert(0, '-');
    }
    Some(out)
}

fn parse_rendered_number(text: &str) -> Option<f64> {
    let mut cleaned: String = text
        .trim()
        .chars()
        .filter(|c| *c != ' ' && *c != '\u{00A0}' && *c != '\u{202F}')
        .collect();
    if cleaned.is_empty() {
        return None;
    }
    if cleaned.contains(',') && !cleaned.contains('.') {
        cleaned = cleaned.replace(',', ".");
    }
    cleaned.parse::<f64>().ok()
}

fn css_font_family(name: &str) -> String {
    let clean: String = name
        .chars()
        .filter(|c| !matches!(c, ';' | ':' | '{' | '}' | '<' | '>' | '"' | '\'' | '\\'))
        .collect();
    let clean = clean.trim();
    if clean.chars().all(|c| c.is_ascii_alphanumeric() || c == ' ') {
        format!("'{}', sans-serif", clean)
    } else {
        "sans-serif".to_string()
    }
}

/// Formats a decimal value with up to two fractional digits (no trailing 0s).
fn fmt_mm(value_tenths: i64) -> String {
    let v = value_tenths as f64 / 10.0;
    let s = format!("{:.2}", v);
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() {
        "0".to_string()
    } else {
        s.to_string()
    }
}

/// Parses a decoded `CONFIG` template resource (`MOXCEL...BOM...V8 text`).
pub fn parse_mxl(bytes: &[u8]) -> Result<MxlTemplate, String> {
    if !bytes.starts_with(b"MOXCEL") {
        return Err("не MXL-макет: нет сигнатуры MOXCEL".to_string());
    }
    let limit = bytes.len().min(128);
    let bom = bytes[..limit]
        .windows(3)
        .position(|w| w == [0xEF, 0xBB, 0xBF])
        .ok_or_else(|| "MXL-макет: не найден UTF-8 BOM после заголовка MOXCEL".to_string())?;
    let text = std::str::from_utf8(&bytes[bom + 3..])
        .map_err(|e| format!("MXL-макет: текст не в UTF-8: {}", e))?;
    parse_mxl_text(text)
}

/// Parses the V8 text of an MXL template (BOM optional).
pub fn parse_mxl_text(text: &str) -> Result<MxlTemplate, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let value = parse_v8_json(text).map_err(|e| format!("MXL-макет: {}", e))?;
    parse_mxl_value(&value)
}

/// Cheap MOXCEL header check: signature plus a UTF-8 BOM within the first
/// 128 bytes (the same window [`parse_mxl`] uses).
fn mxl_header_ok(bytes: &[u8]) -> bool {
    if !bytes.starts_with(b"MOXCEL") {
        return false;
    }
    let limit = bytes.len().min(128);
    bytes[..limit].windows(3).any(|w| w == [0xEF, 0xBB, 0xBF])
}

/// Creates a lazy template from already-validated raw bytes.
fn make_lazy(raw: Vec<u8>, compressed: bool) -> MxlTemplate {
    MxlTemplate {
        lazy: Some(Arc::new(MxlSource {
            raw,
            compressed,
            decoded: OnceLock::new(),
        })),
        ..Default::default()
    }
}

/// Wraps a CONFIG resource payload (raw DEFLATE or plain `MOXCEL...` bytes)
/// into a lazy template without inflating/parsing the V8 text up front.
///
/// Returns `None` when the payload is not an MXL template (non-MOXCEL or
/// truncated header). The full parse happens on the first access through
/// [`MxlTemplate::decoded`] or any rendering method and is memoized; a
/// payload that fails the full parse behaves like an empty template.
pub fn parse_mxl_lazy_owned(raw: Vec<u8>) -> Option<MxlTemplate> {
    if raw.len() < 9 {
        return None;
    }
    if raw.starts_with(b"MOXCEL") {
        if !mxl_header_ok(&raw) {
            return None;
        }
        return Some(make_lazy(raw, false));
    }
    let (prefix, _) = crate::meta::loader::inflate_raw_prefix(&raw, 128).ok()?;
    if !mxl_header_ok(&prefix) {
        return None;
    }
    Some(make_lazy(raw, true))
}

/// Borrowing variant of [`parse_mxl_lazy_owned`].
pub fn parse_mxl_lazy(raw: &[u8]) -> Option<MxlTemplate> {
    parse_mxl_lazy_owned(raw.to_vec())
}

/// Parses the already-decoded V8 value of an MXL template.
pub fn parse_mxl_value(value: &V8Value) -> Result<MxlTemplate, String> {
    let root = value
        .as_list()
        .ok_or_else(|| "MXL-макет: корневое значение не является списком".to_string())?;
    let mut template = MxlTemplate::default();
    if let Some((start, end)) = detect_row_stream(root) {
        let mut pos = start;
        let mut total_cells = 0usize;
        let mut pool = StringPool::new();
        while pos < end && pos + 3 <= root.len() {
            let coord = int_of(&root[pos]).unwrap_or(0).max(0) as usize;
            let count = int_of(&root[pos + 2]).unwrap_or(0).max(0) as usize;
            let Some(rec_len) = count.checked_mul(2).and_then(|n| n.checked_add(3)) else {
                break;
            };
            let Some(rec_end) = pos.checked_add(rec_len) else {
                break;
            };
            if rec_end > end || total_cells.saturating_add(count) > MAX_CELLS {
                break;
            }
            let mut cells = Vec::with_capacity(count.min(4096));
            for k in 0..count {
                let col = int_of(&root[pos + 3 + 2 * k])
                    .filter(|c| *c >= 0)
                    .map(|c| c as usize)
                    .unwrap_or(0);
                if let Some(cell) = parse_cell(col, &root[pos + 4 + 2 * k], &mut pool) {
                    cells.push(cell);
                }
            }
            total_cells += count;
            cells.sort_by_key(|c| c.col);
            cells.shrink_to_fit();
            template.rows.push(MxlRow {
                index: coord,
                cells,
            });
            pos = rec_end;
        }
        template.rows.sort_by_key(|r| r.index);
        template.rows.shrink_to_fit();
    }
    template.areas = parse_areas(root);
    template.merges = parse_merges(root);
    parse_settings(root, &mut template);
    let (cols, heights) = collect_dimensions(&template.rows, &template.formats);
    template.column_widths = cols;
    template.row_heights = heights;
    template.areas.shrink_to_fit();
    template.formats.shrink_to_fit();
    template.fonts.shrink_to_fit();
    template.colors.shrink_to_fit();
    template.number_formats.shrink_to_fit();
    template.merges.shrink_to_fit();
    Ok(template)
}

/// Returns true when `list` has the `{count, name, spec, ...}` shape of the
/// named-area metadata list.
fn is_area_list(list: &[V8Value]) -> bool {
    let Some(count) = list.first().and_then(int_of) else {
        return false;
    };
    if count < 1 || list.len() != (1 + 2 * count as usize) {
        return false;
    }
    for i in 0..count as usize {
        if !matches!(list.get(1 + 2 * i), Some(V8Value::Str(_)))
            || !matches!(list.get(2 + 2 * i), Some(V8Value::List(_)))
        {
            return false;
        }
    }
    true
}

/// Extracts named areas from the root lists `{count, name, spec, ...}`.
fn parse_areas(root: &[V8Value]) -> Vec<MxlArea> {
    let mut areas = Vec::new();
    for item in root {
        let Some(list) = item.as_list() else {
            continue;
        };
        if !is_area_list(list) {
            continue;
        }
        let count = int_of(&list[0]).unwrap_or(0).max(0) as usize;
        for i in 0..count {
            let name = list[1 + 2 * i].as_str().unwrap_or("").trim().to_string();
            if name.is_empty() {
                continue;
            }
            if let Some(area) = parse_area_spec(&name, &list[2 + 2 * i]) {
                if !areas
                    .iter()
                    .any(|a: &MxlArea| a.name.to_lowercase() == area.name.to_lowercase())
                {
                    areas.push(area);
                }
            }
        }
    }
    areas
}

/// Decodes palette colour entries (`{3, kind, [args]}`) from the trailing
/// settings and returns the palette plus the next unread index.
fn parse_colors(root: &[V8Value], start: usize) -> Option<(Vec<MxlColor>, usize)> {
    let count = int_of(root.get(start)?)?;
    if count < 0 || count as usize > MAX_COLORS {
        return None;
    }
    let count = count as usize;
    let end = start.checked_add(1)?.checked_add(count)?;
    if end > root.len() {
        return None;
    }
    let mut colors = Vec::with_capacity(count);
    for item in &root[start + 1..end] {
        let list = item.as_list();
        let parsed = list.and_then(|l| {
            let kind = int_of(l.first()?)?;
            let sub = int_of(l.get(1)?)?;
            let args: Vec<i64> = l
                .get(2)
                .and_then(|v| v.as_list())
                .map(|a| {
                    a.iter()
                        .map(|v| int_of(v).unwrap_or(0))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if kind != 3 {
                return Some(MxlColor::Unknown(args));
            }
            match sub {
                0 => {
                    let v = *args.first()? as i64;
                    let u = (v as u64) & 0xFFFF_FFFF;
                    if u <= 0x00FF_FFFF {
                        Some(MxlColor::Rgb(
                            (u & 0xFF) as u8,
                            ((u >> 8) & 0xFF) as u8,
                            ((u >> 16) & 0xFF) as u8,
                        ))
                    } else {
                        Some(MxlColor::Unknown(args))
                    }
                }
                2 => Some(MxlColor::Palette(*args.first()?)),
                3 => {
                    let code = *args.first()?;
                    let guid = l
                        .get(2)
                        .and_then(|v| v.as_list())
                        .and_then(|a| a.get(1))
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    Some(MxlColor::Theme(code, guid))
                }
                _ => Some(MxlColor::Unknown(args)),
            }
        });
        colors.push(parsed.unwrap_or(MxlColor::Unknown(Vec::new())));
    }
    Some((colors, end))
}

/// Finds and decodes the trailing format table, fonts, number-format patterns
/// and colour palette. Malformed/truncated tails are skipped safely.
fn parse_settings(root: &[V8Value], template: &mut MxlTemplate) {
    let mut table: Option<usize> = None;
    if root.len() >= 6 {
        for k in 0..root.len().saturating_sub(5) {
            if int_of(&root[k]) != Some(1)
                || int_of(&root[k + 1]) != Some(0)
                || int_of(&root[k + 2]) != Some(1)
            {
                continue;
            }
            let Some(n_raw) = int_of(&root[k + 3]) else {
                continue;
            };
            if n_raw < 0 || n_raw as usize > MAX_FORMATS {
                continue;
            }
            let n = n_raw as usize;
            let Some(rec_start) = k.checked_add(4) else {
                continue;
            };
            let Some(rec_end) = rec_start.checked_add(n) else {
                continue;
            };
            if rec_end >= root.len() {
                continue;
            }
            let mut records_ok = true;
            for item in &root[rec_start..rec_end] {
                let Some(list) = item.as_list() else {
                    records_ok = false;
                    break;
                };
                if list.is_empty() || list.len() > 66 {
                    records_ok = false;
                    break;
                }
                let Some(mask) = mask_of(&list[0]) else {
                    records_ok = false;
                    break;
                };
                if mask.count_ones() as usize != list.len() - 1 {
                    records_ok = false;
                    break;
                }
                if list.iter().skip(1).any(|v| int_of(v).is_none() && num_of(v).is_none()) {
                    records_ok = false;
                    break;
                }
            }
            if !records_ok {
                continue;
            }
            let Some(font_count) = int_of(&root[rec_end]) else {
                continue;
            };
            if font_count < 0 || font_count as usize > MAX_FONTS {
                continue;
            }
            let f = font_count as usize;
            let Some(font_end) = rec_end.checked_add(1).and_then(|x| x.checked_add(f)) else {
                continue;
            };
            if font_end > root.len() {
                continue;
            }
            if f > 0 {
                let fonts_ok = root[rec_end + 1..font_end].iter().all(|v| {
                    v.as_list()
                        .map(|l| l.first().and_then(int_of) == Some(7))
                        .unwrap_or(false)
                });
                if !fonts_ok {
                    continue;
                }
            }
            table = Some(k);
            break;
        }
    }
    let Some(k) = table else {
        return;
    };
    let n = int_of(&root[k + 3]).unwrap_or(0).max(0) as usize;
    let rec_start = k + 4;
    let rec_end = rec_start + n;
    let font_count = int_of(&root[rec_end]).unwrap_or(0).max(0) as usize;
    let font_start = rec_end + 1;
    let font_end = font_start + font_count;

    let mut formats = Vec::with_capacity(n);
    for item in &root[rec_start..rec_end] {
        let Some(list) = item.as_list() else {
            break;
        };
        let Some(mask) = mask_of(&list[0]) else {
            break;
        };
        let mut values: Vec<(u8, i64)> = Vec::new();
        let mut bit = 0u8;
        for value in list.iter().skip(1) {
            while bit < 64 && (mask & (1u64 << bit)) == 0 {
                bit += 1;
            }
            if bit >= 64 {
                break;
            }
            let v = int_of(value)
                .or_else(|| num_of(value).map(|f| f as i64))
                .unwrap_or(0);
            values.push((bit, v));
            bit += 1;
        }
        let get = |b: u8| -> Option<i64> {
            values.iter().find(|(x, _)| *x == b).map(|(_, v)| *v)
        };
        let index = |b: u8| -> Option<u32> {
            get(b)
                .filter(|v| *v >= 0 && *v <= u32::MAX as i64)
                .map(|v| v as u32)
        };
        let small = |b: u8| -> Option<i32> { get(b).and_then(|v| i32::try_from(v).ok()) };
        formats.push(MxlFormat {
            mask,
            font: index(0),
            border_left: small(1),
            border_top: small(2),
            border_right: small(3),
            border_bottom: small(4),
            border_color: index(5),
            row_height: small(6),
            column_width: small(7),
            horizontal: small(8),
            vertical: small(9),
            text_color: index(10),
            background: index(11),
            number_format: index(23),
            values,
        });
    }
    formats.shrink_to_fit();

    let mut fonts = Vec::with_capacity(font_count);
    for item in &root[font_start..font_end] {
        let Some(l) = item.as_list() else {
            continue;
        };
        let size_tenths = int_of(l.get(3).unwrap_or(&V8Value::Num(0.0))).unwrap_or(0);
        let weight = int_of(l.get(7).unwrap_or(&V8Value::Num(400.0))).unwrap_or(400);
        let italic = int_of(l.get(8).unwrap_or(&V8Value::Num(0.0))).unwrap_or(0) != 0;
        let underline = int_of(l.get(9).unwrap_or(&V8Value::Num(0.0))).unwrap_or(0) != 0;
        let strikeout = int_of(l.get(10).unwrap_or(&V8Value::Num(0.0))).unwrap_or(0) != 0;
        let name = l
            .iter()
            .skip(4)
            .find_map(|v| match v {
                V8Value::Str(s) if !s.is_empty() => Some(s.clone()),
                _ => None,
            })
            .unwrap_or_default();
        fonts.push(MxlFont {
            name,
            size_tenths,
            weight,
            italic,
            underline,
            strikeout,
        });
    }

    let mut colors = Vec::new();
    let mut number_formats = Vec::new();
    let pos = font_end;
    // Trailing layout after fonts: A, pattern_count + patterns,
    // style_guid_count + guids, palette_count + colours.
    if let Some(a) = root.get(pos) {
        if int_of(a).is_some() {
            if let Some(patterns_count) = root.get(pos + 1).and_then(int_of) {
                if (0..=MAX_PATTERNS as i64).contains(&patterns_count) {
                    let patterns_count = patterns_count as usize;
                    let patterns_start = pos + 2;
                    let Some(patterns_end) = patterns_start.checked_add(patterns_count) else {
                        return;
                    };
                    if patterns_end < root.len() {
                        for item in &root[patterns_start..patterns_end] {
                            number_formats.push(pattern_desc(item));
                        }
                        if let Some(guid_count) = root.get(patterns_end).and_then(int_of) {
                            if (0..=MAX_COLORS as i64).contains(&guid_count) {
                                let post_guids = patterns_end + 1 + guid_count as usize;
                                if let Some((palette, _)) = parse_colors(root, post_guids) {
                                    colors = palette;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    template.formats = formats;
    template.fonts = fonts;
    template.colors = colors;
    template.number_formats = number_formats;
}

/// Readable descriptor for a `["Pattern", [...]]` number-format entry.
fn pattern_desc(value: &V8Value) -> String {
    let Some(list) = value.as_list() else {
        return scalar_text(value);
    };
    if let Some(inner) = list.iter().find_map(|v| v.as_list()) {
        let tokens: Vec<String> = inner
            .iter()
            .map(|v| match v {
                V8Value::Str(s) | V8Value::Atom(s) => s.clone(),
                other => scalar_text(other),
            })
            .collect();
        return tokens.join(":");
    }
    // Tolerate `{"Pattern", "0.00"}` / a flat scalar descriptor.
    if list.len() >= 2 {
        if let Some(text) = match &list[1] {
            V8Value::Str(s) | V8Value::Atom(s) => Some(s.clone()),
            _ => None,
        } {
            if !text.is_empty() {
                return text;
            }
        }
    }
    scalar_text(value)
}

/// Parses the merged-cell range list located three entries before the named
/// area list. Each range is `{col1, row1, col2, row2, flags}`.
fn parse_merges(root: &[V8Value]) -> Vec<MergedRange> {
    let Some(area_i) = root.iter().position(|v| {
        v.as_list()
            .map(|l| is_area_list(l))
            .unwrap_or(false)
    }) else {
        return Vec::new();
    };
    let mut candidate_indices: Vec<usize> = Vec::new();
    if let Some(i) = area_i.checked_sub(3) {
        candidate_indices.push(i);
    }
    for back in 1..=5usize {
        if let Some(i) = area_i.checked_sub(back) {
            if !candidate_indices.contains(&i) {
                candidate_indices.push(i);
            }
        }
    }
    for i in candidate_indices {
        let Some(list) = root.get(i).and_then(|v| v.as_list()) else {
            continue;
        };
        let Some(n_raw) = list.first().and_then(int_of) else {
            continue;
        };
        if n_raw < 0 || n_raw as usize > MAX_CELLS {
            continue;
        }
        let n = n_raw as usize;
        if list.len() != n + 1 {
            continue;
        }
        let mut merges = Vec::new();
        let mut ok = true;
        for item in &list[1..] {
            let Some(entry) = item.as_list() else {
                ok = false;
                break;
            };
            if entry.len() != 5 {
                ok = false;
                break;
            }
            let vals: Option<Vec<i64>> = entry.iter().map(int_of).collect();
            let Some(vals) = vals else {
                ok = false;
                break;
            };
            let (c1, r1, c2, r2) = (vals[0], vals[1], vals[2], vals[3]);
            if c1 < 0 || r1 < 0 || c2 < 0 || r2 < 0 {
                ok = false;
                break;
            }
            let (c1, c2) = (c1 as usize, c2 as usize);
            let (r1, r2) = (r1 as usize, r2 as usize);
            merges.push(MergedRange {
                col_start: c1.min(c2),
                row_start: r1.min(r2),
                col_end: c1.max(c2),
                row_end: r1.max(r2),
                flags: vals[4],
            });
        }
        if ok && (n == 0 || !merges.is_empty()) {
            return merges;
        }
    }
    Vec::new()
}

/// Computes per-column widths and per-row heights (0.1 mm) as the most
/// frequent bit 7 / bit 6 value among the cells of that column/row.
fn collect_dimensions(
    rows: &[MxlRow],
    formats: &[MxlFormat],
) -> (BTreeMap<usize, i64>, BTreeMap<usize, i64>) {
    let mut col_counts: BTreeMap<usize, BTreeMap<i64, usize>> = BTreeMap::new();
    let mut row_counts: BTreeMap<usize, BTreeMap<i64, usize>> = BTreeMap::new();
    for row in rows {
        for cell in &row.cells {
            let Some(fmt_idx) = (cell.format as usize).checked_sub(1) else {
                continue;
            };
            let Some(fmt) = formats.get(fmt_idx) else {
                continue;
            };
            if let Some(w) = fmt.column_width.filter(|v| *v > 0) {
                *col_counts
                    .entry(cell.col as usize)
                    .or_default()
                    .entry(i64::from(w))
                    .or_insert(0) += 1;
            }
            if let Some(h) = fmt.row_height.filter(|v| *v > 0) {
                *row_counts
                    .entry(row.index)
                    .or_default()
                    .entry(i64::from(h))
                    .or_insert(0) += 1;
            }
        }
    }
    let finish = |counts: BTreeMap<usize, BTreeMap<i64, usize>>| -> BTreeMap<usize, i64> {
        counts
            .into_iter()
            .filter_map(|(k, c)| {
                c.into_iter()
                    .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
                    .map(|(v, _)| (k, v))
            })
            .collect()
    };
    (finish(col_counts), finish(row_counts))
}

/// Decodes one area specification. Real specs have the shape
/// `{1, {1, colStart, rowStart, colEnd, rowEnd, guid}, 0}` where `-1`
/// means "not specified" (all rows / all columns).
fn parse_area_spec(name: &str, spec: &V8Value) -> Option<MxlArea> {
    let list = spec.as_list()?;
    // The range lives in the first nested list after the leading marker.
    let range = list
        .iter()
        .filter_map(|item| item.as_list())
        .find(|inner| inner.len() >= 5 && inner.iter().skip(1).take(4).any(|v| int_of(v).is_some()))?;
    let nums: Vec<i64> = range.iter().map(|v| int_of(v).unwrap_or(-1)).collect();
    let (col_a, row_a, col_b, row_b) = if nums.len() >= 6 {
        // {kind, colStart, rowStart, colEnd, rowEnd, guid}
        (nums[1], nums[2], nums[3], nums[4])
    } else if nums.len() >= 5 {
        // Tolerate a missing kind field: {colStart, rowStart, colEnd, rowEnd, guid}.
        (nums[0], nums[1], nums[2], nums[3])
    } else {
        return None;
    };
    let col_range = |a: i64, b: i64| -> Option<(usize, usize)> {
        if a < 0 && b < 0 {
            None
        } else {
            let lo = a.max(0) as usize;
            let hi = if b < 0 { usize::MAX } else { b.max(a) as usize };
            Some((lo, hi))
        }
    };
    let cols = col_range(col_a, col_b);
    let (row_start, row_end) = if row_a < 0 && row_b < 0 {
        (0, usize::MAX)
    } else {
        let lo = row_a.max(0) as usize;
        let hi = if row_b < 0 { usize::MAX } else { row_b.max(row_a) as usize };
        (lo, hi)
    };
    Some(MxlArea {
        name: name.to_string(),
        row_start,
        row_end,
        col_start: cols.map(|c| c.0),
        col_end: cols.map(|c| c.1),
    })
}

/// Explicit inclusive column range of a named area, if it has one.
fn area_col_bounds(area: &MxlArea) -> Option<(usize, usize)> {
    match (area.col_start, area.col_end) {
        (Some(lo), Some(hi)) => Some((lo, hi)),
        _ => None,
    }
}

/// Finds the longest valid flat row-record stream in the root list.
fn detect_row_stream(root: &[V8Value]) -> Option<(usize, usize)> {
    if root.len() < 4 {
        return None;
    }
    let mut best: Option<(usize, usize, usize)> = None;
    for candidate in 0..root.len().saturating_sub(3) {
        let Some(coord) = int_of(&root[candidate]) else {
            continue;
        };
        if coord != 0 {
            continue;
        }
        let mut rows = 0usize;
        let mut previous = -1i64;
        let mut pos = candidate;
        while pos + 3 <= root.len() {
            let Some(row_coord) = int_of(&root[pos]) else { break };
            let Some(_flags) = int_of(&root[pos + 1]) else { break };
            let Some(cell_count) = int_of(&root[pos + 2]) else { break };
            if row_coord <= previous || cell_count < 0 || cell_count > 1_000_000 {
                break;
            }
            let Some(rec_len) = (cell_count as usize)
                .checked_mul(2)
                .and_then(|n| n.checked_add(3))
            else {
                break;
            };
            let Some(end) = pos.checked_add(rec_len) else { break };
            if end > root.len() {
                break;
            }
            let count = cell_count as usize;
            let mut valid = true;
            if count > 0 {
                if !matches!(root[pos + 4], V8Value::List(_)) {
                    valid = false;
                }
                for k in 1..count {
                    let col_idx = pos + 3 + 2 * k;
                    let cell_idx = pos + 4 + 2 * k;
                    if int_of(&root[col_idx]).is_none()
                        || !matches!(root[cell_idx], V8Value::List(_))
                    {
                        valid = false;
                        break;
                    }
                }
                if int_of(&root[pos + 3]).is_none() {
                    valid = false;
                }
            }
            if !valid {
                break;
            }
            rows += 1;
            previous = row_coord;
            pos = end;
        }
        if rows >= 1 && best.map(|(_, _, r)| rows > r).unwrap_or(true) {
            if rows >= 2 || best.is_none() {
                best = Some((candidate, pos, rows));
            }
        }
    }
    best.map(|(start, end, _)| (start, end))
}

fn parse_cell(col: usize, value: &V8Value, pool: &mut StringPool) -> Option<MxlCell> {
    let list = value.as_list()?;
    let ty = list.first().and_then(int_of).unwrap_or(-1);
    let format = list
        .get(1)
        .and_then(int_of)
        .unwrap_or(0)
        .max(0)
        .min(u32::MAX as i64) as u32;
    let mut kind = MxlCellKind::Empty;
    let mut text = String::new();
    let mut parameter: Option<String> = None;
    let mut number: Option<f64> = None;
    match ty {
        0 => {}
        2 => {
            let mut num_kind = MxlCellKind::Number;
            if let Some(v) = list.get(2) {
                match v {
                    V8Value::List(parts) => {
                        let tag = parts.first().and_then(|x| x.as_str()).unwrap_or("");
                        let raw = parts.get(1);
                        if tag.eq_ignore_ascii_case("B") || tag.eq_ignore_ascii_case("BOOL") {
                            num_kind = MxlCellKind::Boolean;
                            text = match raw {
                                Some(V8Value::Bool(b)) => (if *b { "Да" } else { "Нет" }).to_string(),
                                Some(other) => {
                                    if int_of(other).unwrap_or(0) != 0 { "Да" } else { "Нет" }.to_string()
                                }
                                None => "Нет".to_string(),
                            };
                        } else if tag.eq_ignore_ascii_case("S") || tag.eq_ignore_ascii_case("STRING") {
                            num_kind = MxlCellKind::Text;
                            text = raw.map(scalar_text).unwrap_or_default();
                        } else if let Some(n) = raw.and_then(num_of) {
                            number = Some(n);
                            text = format_number(n);
                        } else if let Some(s) = raw.and_then(|x| x.as_str()) {
                            num_kind = MxlCellKind::Text;
                            text = s.to_string();
                        }
                    }
                    V8Value::Num(n) => {
                        number = Some(*n);
                        text = format_number(*n);
                    }
                    other => {
                        num_kind = MxlCellKind::Text;
                        text = scalar_text(other);
                    }
                }
            }
            kind = if text.is_empty() { MxlCellKind::Empty } else { num_kind };
        }
        4 => {
            kind = MxlCellKind::Picture;
            text = list
                .get(2)
                .and_then(|v| match v {
                    V8Value::Str(s) | V8Value::Atom(s)
                        if !s.trim_start().starts_with('#') =>
                    {
                        Some(s.clone())
                    }
                    _ => None,
                })
                .unwrap_or_default();
        }
        8 => {
            kind = MxlCellKind::Text;
            text = list.get(2).map(scalar_text).unwrap_or_default();
        }
        16 => {
            kind = MxlCellKind::Text;
            text = list.get(2).map(localized_text).unwrap_or_default();
        }
        20 => {
            kind = MxlCellKind::Parameter;
            let mut param: Option<String> = None;
            if let Some(parts) = list.get(2).and_then(|v| v.as_list()) {
                if parts.len() >= 2 {
                    if let Some(s) = parts[1].as_str() {
                        param = Some(s.to_string());
                    }
                }
            }
            let default_text = list.get(3).map(localized_text).unwrap_or_default();
            text = default_text;
            if let Some(p) = param {
                if text.trim().is_empty() || text == p {
                    text = format!("[{}]", p);
                }
                parameter = Some(p);
            }
        }
        24 => {
            kind = MxlCellKind::Parameter;
            let param = list.get(2).map(scalar_text).unwrap_or_default();
            let default_text = list.get(3).map(localized_text).unwrap_or_default();
            text = if default_text.trim().is_empty() {
                format!("[{}]", param)
            } else {
                default_text
            };
            if !param.trim().is_empty() {
                parameter = Some(param.trim().to_string());
            }
        }
        28 => {
            kind = MxlCellKind::Field;
            let title = list.get(3).map(scalar_text).unwrap_or_default();
            let note = list.get(4).map(localized_text).unwrap_or_default();
            text = if note.trim().is_empty() { title } else { note };
        }
        48 | 56 => {
            kind = MxlCellKind::Field;
            let title = list.get(2).map(localized_text).unwrap_or_default();
            let note = list.get(3).map(localized_text).unwrap_or_default();
            text = if title.trim().is_empty() { note } else { title };
        }
        64 => {
            kind = MxlCellKind::Picture;
            text = list
                .get(2)
                .and_then(|v| match v {
                    V8Value::Str(s) | V8Value::Atom(s)
                        if !s.trim_start().starts_with('#') =>
                    {
                        Some(s.clone())
                    }
                    _ => None,
                })
                .unwrap_or_default();
        }
        _ => {
            kind = MxlCellKind::Other;
            text = list
                .iter()
                .skip(2)
                .find_map(|v| match v {
                    V8Value::List(_) => {
                        let t = localized_text(v);
                        if t.is_empty() { None } else { Some(t) }
                    }
                    other => {
                        let t = scalar_text(other);
                        if t.is_empty() { None } else { Some(t) }
                    }
                })
                .unwrap_or_default();
        }
    }
    Some(MxlCell {
        col: col.min(u32::MAX as usize) as u32,
        text: pool.intern(text),
        kind,
        format,
        parameter: parameter.map(|p| pool.intern(p)),
        number: number.map(Box::new),
    })
}

/// Picks the best presentation from a localized-string wrapper
/// `{1, n, {"ru", "..."}, {"en", "..."}}`: Russian first, then the first
/// non-empty language.
fn localized_text(value: &V8Value) -> String {
    let Some(list) = value.as_list() else {
        return scalar_text(value);
    };
    if list.len() < 3 {
        return scalar_text(value);
    }
    let count = int_of(&list[1]).unwrap_or(0).max(0) as usize;
    let mut first_non_empty: Option<String> = None;
    let mut russian: Option<String> = None;
    for item in list.iter().skip(2).take(if count == 0 { usize::MAX } else { count }) {
        let Some(pair) = item.as_list() else { continue };
        let lang = pair.first().map(|v| scalar_text(v).to_lowercase()).unwrap_or_default();
        let text = pair.get(1).map(scalar_text).unwrap_or_default();
        let lang_key = lang.trim().trim_start_matches('\u{feff}').to_string();
        if lang_key == "ru" || lang_key.starts_with("ru_") || lang_key.starts_with("ru-") {
            if russian.as_deref().map(str::is_empty).unwrap_or(true) {
                russian = Some(text.clone());
            }
        }
        if first_non_empty.is_none() && !text.is_empty() {
            first_non_empty = Some(text);
        }
    }
    match russian {
        Some(text) if !text.is_empty() => text,
        _ => first_non_empty.unwrap_or_default(),
    }
}

fn scalar_text(value: &V8Value) -> String {
    match value {
        V8Value::Str(s) | V8Value::Atom(s) => s.clone(),
        V8Value::Num(n) => format_number(*n),
        V8Value::Bool(b) => (if *b { "Да" } else { "Нет" }).to_string(),
        V8Value::List(list) => {
            if list.len() >= 3 && int_of(&list[0]) == Some(1) && matches!(list[1], V8Value::Num(_)) {
                localized_text(value)
            } else {
                list.iter()
                    .find_map(|v| {
                        let t = scalar_text(v);
                        if t.is_empty() { None } else { Some(t) }
                    })
                    .unwrap_or_default()
            }
        }
    }
}

fn format_number(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        let s = format!("{}", n);
        s
    }
}

fn int_of(value: &V8Value) -> Option<i64> {
    match value {
        V8Value::Num(n) if n.is_finite() => Some(*n as i64),
        V8Value::Atom(a) => a.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn num_of(value: &V8Value) -> Option<f64> {
    match value {
        V8Value::Num(n) => Some(*n),
        V8Value::Atom(a) => a.trim().parse::<f64>().ok(),
        _ => None,
    }
}

/// Converts a non-negative numeric value into a 64-bit mask.
fn mask_of(value: &V8Value) -> Option<u64> {
    match value {
        V8Value::Num(n) if n.is_finite() && *n >= 0.0 && *n <= 9_007_199_254_740_991.0 => {
            Some(*n as u64)
        }
        V8Value::Atom(a) => a.trim().parse::<u64>().ok(),
        V8Value::Str(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

/// Whether `candidate` looks like a 1C template parameter name (ignoring
/// numeric-looking bracket expressions such as `A[1]` or array indexes).
pub fn is_parameter_name(candidate: &str) -> bool {
    let t = candidate.trim();
    if t.is_empty() || t.chars().count() > 64 {
        return false;
    }
    if t.chars().any(|c| c == '\n' || c == '\r' || c == '[' || c == ']' || c == '"' || c == '\'') {
        return false;
    }
    let mut chars = t.chars();
    let Some(first) = chars.next() else { return false };
    if !(first.is_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | ' ' | '-'))
}

/// Extracts unique parameter names from `[Имя]` placeholders in `text`.
pub fn extract_parameters(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            if let Some(rel) = text[i + 1..].find(']') {
                let end = i + 1 + rel;
                let candidate = &text[i + 1..end];
                if is_parameter_name(candidate) {
                    let name = candidate.trim().to_string();
                    if !out.iter().any(|x| x.to_lowercase() == name.to_lowercase()) {
                        out.push(name);
                    }
                    i = end + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

fn lookup_param<'a>(params: &'a MxlParams, name: &str) -> Option<&'a str> {
    if let Some(v) = params.get(name) {
        return Some(v.as_str());
    }
    let want = name.trim().to_lowercase();
    params
        .iter()
        .find(|(k, _)| k.trim().to_lowercase() == want)
        .map(|(_, v)| v.as_str())
}

/// Substitutes `[Имя]` placeholders from `params` (case-insensitive). Unknown
/// placeholders and index-like brackets are left untouched.
pub fn substitute_parameters(text: &str, params: &MxlParams) -> String {
    if params.is_empty() || !text.contains('[') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            if let Some(rel) = text[i + 1..].find(']') {
                let end = i + 1 + rel;
                let candidate = &text[i + 1..end];
                if is_parameter_name(candidate) {
                    let name = candidate.trim();
                    if let Some(value) = lookup_param(params, name) {
                        out.push_str(value);
                    } else {
                        out.push_str(&text[i..=end]);
                    }
                    i = end + 1;
                    continue;
                }
            }
        }
        let ch = text[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

impl MxlTemplate {
    /// Returns the decoded view of this template.
    ///
    /// For eager templates (`lazy = None`) this is simply `&self`. For a lazy
    /// template created from a CONFIG resource, the raw payload is inflated
    /// and parsed on the first call and memoized in the shared source; if the
    /// payload cannot be decoded, a shared empty template is returned.
    pub fn decoded(&self) -> &MxlTemplate {
        match &self.lazy {
            None => self,
            Some(source) => source
                .decoded
                .get_or_init(|| source.decode())
                .as_deref()
                .unwrap_or(&EMPTY_MXL),
        }
    }

    /// True when the payload is still stored in its compact raw form.
    pub fn is_lazy(&self) -> bool {
        self.lazy.is_some()
    }

    /// Size in bytes of the retained compressed/raw source, if lazy.
    pub fn lazy_source_len(&self) -> Option<usize> {
        self.lazy.as_ref().map(|source| source.raw.len())
    }

    /// True once a lazy payload has been decoded and cached.
    pub fn is_materialized(&self) -> bool {
        match &self.lazy {
            None => true,
            Some(source) => source.decoded.get().is_some(),
        }
    }

    /// Names of named areas in metadata order.
    pub fn area_names(&self) -> Vec<&str> {
        let this = self.decoded();
        this.areas.iter().map(|a| a.name.as_str()).collect()
    }

    /// Finds a named area (case-insensitive).
    pub fn area(&self, name: &str) -> Option<&MxlArea> {
        let this = self.decoded();
        let want = name.trim().to_lowercase();
        this.areas.iter().find(|a| a.name.trim().to_lowercase() == want)
    }

    /// Highest row coordinate present in the template (0 for an empty one).
    pub fn max_row(&self) -> usize {
        let this = self.decoded();
        this.rows.iter().map(|r| r.index).max().unwrap_or(0)
    }

    /// Decoded format record for a cell (`None` for default format 0 or an
    /// out-of-range index).
    pub fn cell_format(&self, cell: &MxlCell) -> Option<&MxlFormat> {
        let this = self.decoded();
        let idx = (cell.format as usize).checked_sub(1)?;
        this.formats.get(idx)
    }

    /// Resolved style of a cell (font, colours, borders, alignment).
    /// Explicit RGB colours only (kept for backwards compatibility); use
    /// [`Self::cell_style_resolved`] to also resolve the modeled palette/theme
    /// subset.
    pub fn cell_style(&self, cell: &MxlCell) -> Option<MxlCellStyle> {
        self.cell_style_impl(cell, false)
    }

    /// Resolved style including modeled palette/theme colours.
    pub fn cell_style_resolved(&self, cell: &MxlCell) -> Option<MxlCellStyle> {
        self.cell_style_impl(cell, true)
    }

    fn cell_style_impl(&self, cell: &MxlCell, resolve_modeled: bool) -> Option<MxlCellStyle> {
        let this = self.decoded();
        let fmt = this.cell_format(cell)?;
        let font = fmt.font.and_then(|i| this.fonts.get(i as usize));
        let color_at = |idx: Option<u32>| -> Option<[u8; 3]> {
            idx.and_then(|i| this.colors.get(i as usize)).and_then(|c| {
                if resolve_modeled {
                    c.resolved_rgb()
                } else {
                    c.rgb()
                }
            })
        };
        Some(MxlCellStyle {
            font_index: fmt.font.map(|i| i as usize),
            font_name: font.map(|f| f.name.clone()),
            font_size_tenths: font.map(|f| f.size_tenths).unwrap_or(0),
            bold: font.map(|f| f.bold()).unwrap_or(false),
            italic: font.map(|f| f.italic).unwrap_or(false),
            underline: font.map(|f| f.underline).unwrap_or(false),
            strikeout: font.map(|f| f.strikeout).unwrap_or(false),
            text_color: color_at(fmt.text_color),
            background: color_at(fmt.background),
            border_left: fmt.border_left.map(|v| v != 0).unwrap_or(false),
            border_top: fmt.border_top.map(|v| v != 0).unwrap_or(false),
            border_right: fmt.border_right.map(|v| v != 0).unwrap_or(false),
            border_bottom: fmt.border_bottom.map(|v| v != 0).unwrap_or(false),
            border_color: color_at(fmt.border_color),
            horizontal: fmt.horizontal.and_then(|v| MxlHAlign::from_raw(i64::from(v))),
            vertical: fmt.vertical.and_then(|v| MxlVAlign::from_raw(i64::from(v))),
            number_format: fmt.number_format.map(|v| v as usize),
            row_height: fmt.row_height.map(i64::from),
            column_width: fmt.column_width.map(i64::from),
        })
    }

    /// Decoded number-format pattern applied to `cell`, if its format record
    /// sets bit 23 and the pattern table entry exists.
    pub fn cell_number_format(&self, cell: &MxlCell) -> Option<MxlNumberFormat> {
        let this = self.decoded();
        let fmt = this.cell_format(cell)?;
        let index = fmt.number_format? as usize;
        let desc = this.number_formats.get(index)?;
        Some(MxlNumberFormat::parse(desc))
    }

    /// Renders one cell with parameter substitution, picture placeholder and
    /// number-format pattern application. Numeric literal cells use their raw
    /// value; parameter/field cells whose substituted text parses as a number
    /// are formatted with the same pattern.
    pub fn render_cell(&self, cell: &MxlCell, params: &MxlParams) -> String {
        let base = cell.render(params);
        if let Some(format) = self.cell_number_format(cell) {
            if format.is_numeric() {
                let number = cell
                    .number
                    .as_deref()
                    .copied()
                    .or_else(|| parse_rendered_number(&base));
                if let Some(number) = number {
                    if let Some(formatted) = format.format_number(number) {
                        return formatted;
                    }
                }
            }
        }
        base
    }

    /// Merged cell ranges decoded from the template.
    pub fn merged_ranges(&self) -> &[MergedRange] {
        &self.decoded().merges
    }

    /// Merge range covering `(row, col)`, if any.
    pub fn merge_at(&self, row: usize, col: usize) -> Option<&MergedRange> {
        self.decoded().merges.iter().find(|m| m.contains(row, col))
    }

    /// Parameter names referenced in the whole template (or one named area).
    pub fn parameters(&self, area: &str) -> Vec<String> {
        let mut out = Vec::new();
        for row in self.rows_in_area(area).unwrap_or_default() {
            for cell in &row.cells {
                for p in cell.parameters() {
                    if !out.iter().any(|x: &String| x.to_lowercase() == p.to_lowercase()) {
                        out.push(p);
                    }
                }
            }
        }
        out
    }

    fn rows_in_area(&self, area: &str) -> Result<Vec<&MxlRow>, String> {
        let this = self.decoded();
        if area.trim().is_empty() {
            return Ok(this.rows.iter().collect());
        }
        let a = this
            .area(area)
            .ok_or_else(|| format!("область макета не найдена: {}", area))?;
        let max = this.max_row();
        let start = a.row_start.min(max);
        let end = a.row_end.min(max);
        let (lo, hi) = if start <= end { (start, end) } else { (end, start) };
        let count = hi.saturating_sub(lo).saturating_add(1);
        if count > 100_000 {
            return Err(format!("область макета {} слишком большая ({} строк)", area, count));
        }
        let by_index: BTreeMap<usize, &MxlRow> =
            this.rows.iter().map(|r| (r.index, r)).collect();
        Ok((lo..=hi).filter_map(|idx| by_index.get(&idx).copied()).collect())
    }

    fn grid_from_rows(
        &self,
        rows: &[&MxlRow],
        area: Option<&MxlArea>,
        params: &MxlParams,
    ) -> Vec<Vec<String>> {
        let col_bounds = area.and_then(area_col_bounds);
        // Render every cell first, then collect the columns that actually
        // contain something (plus an explicit area column range when present).
        let rendered: Vec<BTreeMap<usize, String>> = rows
            .iter()
            .map(|row| {
                row.cells
                    .iter()
                    .filter_map(|cell| {
                        let col = cell.col as usize;
                        if let Some((lo, hi)) = col_bounds {
                            if col < lo || col > hi {
                                return None;
                            }
                        }
                        let text = self.render_cell(cell, params);
                        if text.is_empty() {
                            None
                        } else {
                            Some((col, text))
                        }
                    })
                    .collect()
            })
            .collect();
        let mut columns: BTreeSet<usize> = BTreeSet::new();
        for row in &rendered {
            for col in row.keys() {
                columns.insert(*col);
            }
        }
        if let Some(a) = area {
            if let (Some(lo), Some(hi)) = (a.col_start, a.col_end) {
                let lo = lo.min(10_000);
                let hi = hi.min(lo.saturating_add(2_000));
                for col in lo..=hi {
                    columns.insert(col);
                }
            }
        }
        let cols: Vec<usize> = columns.into_iter().collect();
        rendered
            .into_iter()
            .map(|row| {
                cols.iter()
                    .map(|c| row.get(c).cloned().unwrap_or_default())
                    .collect()
            })
            .collect()
    }

    /// Renders a named area (or the whole template for an empty name) into a
    /// rectangular grid of presented cell strings with parameters substituted.
    pub fn render_rows(&self, area: &str, params: &MxlParams) -> Result<Vec<Vec<String>>, String> {
        let this = self.decoded();
        let rows = this.rows_in_area(area)?;
        let a = if area.trim().is_empty() { None } else { this.area(area) };
        Ok(this.grid_from_rows(&rows, a, params))
    }

    /// Renders the whole template into a grid.
    pub fn render_all(&self, params: &MxlParams) -> Vec<Vec<String>> {
        let this = self.decoded();
        let rows: Vec<&MxlRow> = this.rows.iter().collect();
        this.grid_from_rows(&rows, None, params)
    }

    /// Renders a named area as tab-separated text lines (trailing empty cells
    /// are trimmed). An empty area name renders the whole template.
    pub fn render_text(&self, area: &str, params: &MxlParams) -> Result<String, String> {
        let grid = self.render_rows(area, params)?;
        Ok(grid_to_text(&grid))
    }

    /// Renders the whole template as text.
    pub fn render_all_text(&self, params: &MxlParams) -> String {
        grid_to_text(&self.render_all(params))
    }

    /// Renders a named area as a standalone HTML document, including merged
    /// cells (`rowspan`/`colspan`), fonts (bold/italic/underline/size/family),
    /// alignment, explicit RGB colours, borders and column widths/row heights.
    pub fn render_html(
        &self,
        area: &str,
        params: &MxlParams,
        title: &str,
    ) -> Result<String, String> {
        self.render_area_html(area, params, title)
    }

    /// Renders the whole template as a standalone HTML document.
    pub fn render_all_html(&self, params: &MxlParams, title: &str) -> String {
        self.render_area_html("", params, title)
            .unwrap_or_else(|_| grid_to_html(&self.render_all(params), title))
    }

    /// HTML renderer shared by `render_html` and `render_all_html`.
    fn render_area_html(
        &self,
        area: &str,
        params: &MxlParams,
        title: &str,
    ) -> Result<String, String> {
        let this = self.decoded();
        let rows = this.rows_in_area(area)?;
        let a = if area.trim().is_empty() { None } else { this.area(area) };
        let col_bounds = a.and_then(area_col_bounds);
        let row_coords: Vec<usize> = rows.iter().map(|r| r.index).collect();
        let mut col_set: BTreeSet<usize> = BTreeSet::new();
        for row in &rows {
            for cell in &row.cells {
                let col = cell.col as usize;
                if let Some((lo, hi)) = col_bounds {
                    if col < lo || col > hi {
                        continue;
                    }
                }
                if col <= 100_000 {
                    col_set.insert(col);
                }
            }
        }
        if let Some(a) = a {
            if let (Some(lo), Some(hi)) = (a.col_start, a.col_end) {
                let lo = lo.min(10_000);
                let hi = hi.min(lo.saturating_add(MAX_HTML_COLS));
                for col in lo..=hi {
                    col_set.insert(col);
                }
            }
        }
        for m in &this.merges {
            if let Some((lo, hi)) = col_bounds {
                if m.col_start < lo || m.col_start > hi {
                    continue;
                }
            }
            if row_coords.iter().any(|r| *r >= m.row_start && *r <= m.row_end) {
                let lo = m.col_start.min(100_000);
                let hi = m.col_end.min(lo.saturating_add(MAX_HTML_COLS));
                for col in lo..=hi {
                    if let Some((blo, bhi)) = col_bounds {
                        if col < blo || col > bhi {
                            continue;
                        }
                    }
                    col_set.insert(col);
                }
            }
        }
        if col_set.len() > MAX_HTML_COLS {
            return Err(format!(
                "область макета {} слишком широкая ({} колонок)",
                area,
                col_set.len()
            ));
        }
        let cols: Vec<usize> = col_set.into_iter().collect();
        if rows.len().saturating_mul(cols.len()) > MAX_HTML_CELLS {
            return Err(format!(
                "область макета {} слишком большая ({} строк x {} колонок)",
                area,
                rows.len(),
                cols.len()
            ));
        }
        let row_pos: BTreeMap<usize, usize> = row_coords
            .iter()
            .enumerate()
            .map(|(i, r)| (*r, i))
            .collect();
        let col_pos: BTreeMap<usize, usize> = cols
            .iter()
            .enumerate()
            .map(|(i, c)| (*c, i))
            .collect();

        let mut merges_at: BTreeMap<(usize, usize), (usize, usize)> = BTreeMap::new();
        let mut covered: BTreeSet<(usize, usize)> = BTreeSet::new();
        for m in &this.merges {
            if let Some((lo, hi)) = col_bounds {
                if m.col_start < lo || m.col_start > hi {
                    continue;
                }
            }
            let (Some(&ri), Some(&ci)) = (row_pos.get(&m.row_start), col_pos.get(&m.col_start))
            else {
                continue;
            };
            if covered.contains(&(ri, ci)) {
                continue;
            }
            let r_end = row_coords.partition_point(|x| *x <= m.row_end);
            let c_end = cols.partition_point(|x| *x <= m.col_end);
            let rspan = r_end.saturating_sub(ri).max(1).min(rows.len() - ri);
            let cspan = c_end.saturating_sub(ci).max(1).min(cols.len() - ci);
            if rspan == 1 && cspan == 1 {
                continue;
            }
            let mut conflict = false;
            'check: for dr in 0..rspan {
                for dc in 0..cspan {
                    let pos = (ri + dr, ci + dc);
                    if covered.contains(&pos) || merges_at.contains_key(&pos) {
                        conflict = true;
                        break 'check;
                    }
                }
            }
            if conflict {
                continue;
            }
            for dr in 0..rspan {
                for dc in 0..cspan {
                    if dr == 0 && dc == 0 {
                        continue;
                    }
                    covered.insert((ri + dr, ci + dc));
                }
            }
            merges_at.insert((ri, ci), (rspan, cspan));
        }

        let mut out = String::new();
        out.push_str("<!DOCTYPE html>\n<html lang=\"ru\">\n<head>\n<meta charset=\"utf-8\">\n");
        out.push_str(&format!("<title>{}</title>\n", escape_html(title)));
        out.push_str(
            "<style>table{border-collapse:collapse;table-layout:auto}td{padding:2px 4px;vertical-align:top;white-space:pre-wrap}body{font-family:Arial,sans-serif}</style>\n",
        );
        out.push_str("</head>\n<body>\n");
        if !title.is_empty() {
            out.push_str(&format!("<h1>{}</h1>\n", escape_html(title)));
        }
        out.push_str("<table>\n");
        if !this.column_widths.is_empty() && !cols.is_empty() {
            out.push_str("<colgroup>");
            for c in &cols {
                if let Some(w) = this.column_widths.get(c) {
                    out.push_str(&format!("<col style=\"width:{}mm\">", fmt_mm(*w)));
                } else {
                    out.push_str("<col>");
                }
            }
            out.push_str("</colgroup>\n");
        }
        for (ri, row) in rows.iter().enumerate() {
            out.push_str("<tr");
            if let Some(h) = this.row_heights.get(&row.index) {
                out.push_str(&format!(" style=\"height:{}mm\"", fmt_mm(*h)));
            }
            out.push('>');
            for (ci, col) in cols.iter().enumerate() {
                if covered.contains(&(ri, ci)) {
                    continue;
                }
                let cell = row.cells.iter().find(|c| {
                    let ccol = c.col as usize;
                    ccol == *col
                        && col_bounds
                            .map(|(lo, hi)| ccol >= lo && ccol <= hi)
                            .unwrap_or(true)
                });
                let text = cell.map(|c| self.render_cell(c, params)).unwrap_or_default();
                let css = cell
                    .and_then(|c| this.cell_style_resolved(c))
                    .map(|s| s.css())
                    .unwrap_or_default();
                let (rs, cs) = merges_at.get(&(ri, ci)).copied().unwrap_or((1, 1));
                out.push_str("<td");
                if cs > 1 {
                    out.push_str(&format!(" colspan=\"{}\"", cs));
                }
                if rs > 1 {
                    out.push_str(&format!(" rowspan=\"{}\"", rs));
                }
                if !css.is_empty() {
                    out.push_str(&format!(" style=\"{}\"", escape_html(&css)));
                }
                out.push('>');
                out.push_str(&escape_html(&text));
                out.push_str("</td>");
            }
            out.push_str("</tr>\n");
        }
        out.push_str("</table>\n</body>\n</html>\n");
        Ok(out)
    }

    /// Converts a named area into a [`ReportTable`] (no synthetic header row;
    /// the template's own header rows stay in the data).
    pub fn to_report_table(&self, area: &str, params: &MxlParams) -> Result<ReportTable, String> {
        let rows = self.render_rows(area, params)?;
        Ok(ReportTable { columns: Vec::new(), rows })
    }

    /// Converts the whole template into a [`ReportTable`].
    pub fn to_report_table_all(&self, params: &MxlParams) -> ReportTable {
        ReportTable { columns: Vec::new(), rows: self.render_all(params) }
    }

    /// Renders a named area (or the whole template for an empty name) to CSV
    /// with UTF-8 BOM and CRLF line endings (via [`ReportTable::to_csv`]).
    pub fn to_csv(&self, area: &str, params: &MxlParams) -> Result<String, String> {
        Ok(self.to_report_table(area, params)?.to_csv())
    }

    /// Renders a named area to SpreadsheetML 2003 XML (Excel-compatible).
    pub fn to_spreadsheet_xml(
        &self,
        area: &str,
        params: &MxlParams,
        sheet_name: &str,
    ) -> Result<String, String> {
        Ok(self
            .to_report_table(area, params)?
            .to_spreadsheet_xml_with_sheet_name(sheet_name))
    }

    /// Renders a named area as a standalone HTML document and writes it to
    /// `path`.
    pub fn save_html(
        &self,
        area: &str,
        params: &MxlParams,
        title: &str,
        path: impl AsRef<std::path::Path>,
    ) -> Result<(), String> {
        let html = self.render_html(area, params, title)?;
        std::fs::write(path, html).map_err(|e| e.to_string())
    }

    /// Renders a named area to CSV and writes it to `path`.
    pub fn save_csv(
        &self,
        area: &str,
        params: &MxlParams,
        path: impl AsRef<std::path::Path>,
    ) -> Result<(), String> {
        let csv = self.to_csv(area, params)?;
        std::fs::write(path, csv).map_err(|e| e.to_string())
    }

    /// Renders a named area to SpreadsheetML 2003 XML and writes it to `path`.
    pub fn save_spreadsheet_xml(
        &self,
        area: &str,
        params: &MxlParams,
        sheet_name: &str,
        path: impl AsRef<std::path::Path>,
    ) -> Result<(), String> {
        let xml = self.to_spreadsheet_xml(area, params, sheet_name)?;
        std::fs::write(path, xml).map_err(|e| e.to_string())
    }
}

/// Substitutes `[Имя]` placeholders in every cell of a rendered grid.
pub fn substitute_grid(grid: &[Vec<String>], params: &MxlParams) -> Vec<Vec<String>> {
    grid.iter()
        .map(|row| row.iter().map(|cell| substitute_parameters(cell, params)).collect())
        .collect()
}

/// Renders a raw grid (as produced by [`MxlTemplate::render_rows`]) with
/// parameters substituted: tab-separated cells, CRLF lines, trailing empty
/// cells trimmed.
pub fn render_grid_text(grid: &[Vec<String>], params: &MxlParams) -> String {
    let substituted = substitute_grid(grid, params);
    grid_to_text(&substituted)
}

/// Collects unique `[Имя]` parameter names from all cells of a raw grid.
pub fn collect_grid_parameters(grid: &[Vec<String>]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for row in grid {
        for cell in row {
            for name in extract_parameters(cell) {
                if !out.iter().any(|x: &String| x.to_lowercase() == name.to_lowercase()) {
                    out.push(name);
                }
            }
        }
    }
    out
}

fn grid_to_text(grid: &[Vec<String>]) -> String {
    let mut out = String::new();
    for (i, row) in grid.iter().enumerate() {
        if i > 0 {
            out.push_str("\r\n");
        }
        let mut last = row.len();
        while last > 0 && row[last - 1].is_empty() {
            last -= 1;
        }
        for (j, cell) in row[..last].iter().enumerate() {
            if j > 0 {
                out.push('\t');
            }
            out.push_str(cell);
        }
    }
    out
}

/// Plain grid-to-HTML fallback (no styles or merges).
fn grid_to_html(grid: &[Vec<String>], title: &str) -> String {
    let mut out = String::new();
    out.push_str("<!DOCTYPE html>\n<html lang=\"ru\">\n<head>\n<meta charset=\"utf-8\">\n");
    out.push_str(&format!("<title>{}</title>\n", escape_html(title)));
    out.push_str(
        "<style>table{border-collapse:collapse}td{border:1px solid #999;padding:4px 8px;vertical-align:top;white-space:pre-wrap}body{font-family:Arial,sans-serif}</style>\n",
    );
    out.push_str("</head>\n<body>\n");
    if !title.is_empty() {
        out.push_str(&format!("<h1>{}</h1>\n", escape_html(title)));
    }
    out.push_str("<table>\n");
    for row in grid {
        out.push_str("<tr>");
        for cell in row {
            out.push_str(&format!("<td>{}</td>", escape_html(cell)));
        }
        out.push_str("</tr>\n");
    }
    out.push_str("</table>\n</body>\n</html>\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;

    fn sample_text() -> String {
        let rows = concat!(
            "0,0,2,0,\r\n",
            "{16,1,{1,1,{\"ru\",\"Заголовок [Организация]\"}},0},1,\r\n",
            "{16,2,{1,2,{\"ru\",\"Товар\"},{\"en\",\"Goods\"}},0},\r\n",
            "1,0,3,0,\r\n",
            "{0,3},1,\r\n",
            "{8,2,\"Просто текст\"},2,\r\n",
            "{2,4,{\"N\",12}},\r\n",
            "2,0,2,0,\r\n",
            "{24,5,\"ДатаДокумента\",{1,1,{\"\",\"Дата\"}},0},1,\r\n",
            "{2,6,{\"B\",1}},0,\r\n",
        );
        let header = concat!(
            "{8,1,11,\r\n",
            "{\"ru\",\"ru\",1,2,\"ru\",\"Русский\",\"Русский\",\"en\",\"Английский\",\"Английский\",0},\r\n",
            "{128,72},\r\n{0},0,\r\n{0,0},\r\n{0,0},\r\n{0,0},\r\n{0,0},\r\n{0,0},\r\n{0,0},\r\n",
            "1,2,3,0,0,1,0,\r\n",
        );
        let areas = concat!(
            "{2,\"Шапка\",{1,{1,-1,0,-1,0,00000000-0000-0000-0000-000000000000},0},",
            "\"Строка\",{1,{1,-1,1,-1,1,00000000-0000-0000-0000-000000000000},0}},",
            "\"\",{0}\r\n",
        );
        format!("{}{}{}}}", header, rows, areas)
    }

    #[test]
    fn parses_rows_cells_and_areas() {
        let tpl = parse_mxl_text(&sample_text()).expect("parse");
        assert_eq!(tpl.rows.len(), 3);
        let names = tpl.area_names();
        assert_eq!(names, vec!["Шапка", "Строка"]);
        let header = tpl.area("шапка").unwrap();
        assert_eq!((header.row_start, header.row_end), (0, 0));
        let line = tpl.area("Строка").unwrap();
        assert_eq!((line.row_start, line.row_end), (1, 1));

        let row0 = &tpl.rows[0];
        assert_eq!(row0.cells.len(), 2);
        assert_eq!(row0.cells[0].kind, MxlCellKind::Text);
        assert_eq!(row0.cells[0].text, "Заголовок [Организация]");
        assert_eq!(row0.cells[1].text, "Товар");

        let row1 = &tpl.rows[1];
        assert_eq!(row1.cells.len(), 3); // empty col 0 is still a cell
        assert_eq!(row1.cells[0].kind, MxlCellKind::Empty);
        assert_eq!(row1.cells[1].text, "Просто текст");
        assert_eq!(row1.cells[1].col, 1);
        assert_eq!(row1.cells[2].col, 2);
        assert_eq!(row1.cells[2].text, "12");

        let row2 = &tpl.rows[2];
        assert_eq!(row2.cells[0].kind, MxlCellKind::Parameter);
        assert_eq!(row2.cells[0].parameter.as_deref(), Some("ДатаДокумента"));
        assert_eq!(row2.cells[1].text, "Да");
        assert_eq!(row2.cells[1].kind, MxlCellKind::Boolean);
    }

    #[test]
    fn render_substitutes_parameters_and_escapes_html() {
        let tpl = parse_mxl_text(&sample_text()).expect("parse");
        let mut params = MxlParams::new();
        params.insert("Организация".into(), "ООО \"Ромашка\" <тест>".into());
        params.insert("ДатаДокумента".into(), "21.12.2026".into());

        let text = tpl.render_text("Шапка", &params).unwrap();
        assert!(text.contains("Заголовок ООО \"Ромашка\" <тест>"));
        let text = tpl.render_text("Строка", &params).unwrap();
        assert!(text.contains("Просто текст\t12"));
        let text = tpl.render_text("", &params).unwrap();
        assert!(text.contains("21.12.2026"));
        assert!(text.contains("Да"));

        let html = tpl.render_html("Шапка", &params, "Печать").unwrap();
        assert!(html.contains("&lt;тест&gt;"));
        assert!(html.contains("&quot;"));
        assert!(html.contains("<title>Печать</title>"));

        let table = tpl.to_report_table("Строка", &params).unwrap();
        assert_eq!(table.rows.len(), 1);
        assert_eq!(table.rows[0][0], "Просто текст");

        let unknown = tpl.render_text("НетТакой", &params).unwrap_err();
        assert!(unknown.contains("область макета не найдена"));

        assert!(tpl.parameters("").iter().any(|p| p == "Организация"));
        assert!(tpl.parameters("").iter().any(|p| p == "ДатаДокумента"));
    }

    #[test]
    fn bracket_indexes_are_not_parameters() {
        assert_eq!(extract_parameters("A[1] - (A[2] + ... + A[n])"), vec!["n"]);
        let mut params = MxlParams::new();
        params.insert("1".into(), "X".into());
        assert_eq!(substitute_parameters("A[1] и [Дата]", &params), "A[1] и [Дата]");
        params.insert("дата".into(), "сегодня".into());
        assert_eq!(substitute_parameters("A[1] и [Дата]", &params), "A[1] и сегодня");
    }

    #[test]
    fn parse_mxl_decodes_moxcel_container_and_rejects_garbage() {
        let text = sample_text();
        let mut bytes = b"MOXCEL".to_vec();
        bytes.extend_from_slice(&[0, 8, 0, 1, 0, 11, 0]);
        bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
        bytes.extend_from_slice(text.as_bytes());
        let tpl = parse_mxl(&bytes).expect("moxcel");
        assert_eq!(tpl.rows.len(), 3);

        assert!(parse_mxl(b"{8,1,11}").is_err());
        assert!(parse_mxl(b"MOXCEL\0\0\0").is_err());
        let mut broken = bytes.clone();
        broken.extend_from_slice(b"trailing");
        assert!(parse_mxl(&broken).is_err());
    }

    #[test]
    fn empty_or_single_row_templates_do_not_panic() {
        let empty = parse_mxl_text("{8,1,11,{0},0}").unwrap();
        assert!(empty.rows.is_empty());
        assert!(empty.render_text("", &MxlParams::new()).unwrap().is_empty());
        let single = parse_mxl_text(
            "{8,1,11,{0},0,1,2,1,0,0,1,0,{16,1,{1,1,{\"ru\",\"Одна строка\"}},0},0}",
        )
        .unwrap();
        assert_eq!(single.rows.len(), 1);
        assert_eq!(single.rows[0].cells[0].text, "Одна строка");
    }

    /// Synthetic template with fonts, palette, formats, a merge, widths and
    /// heights. Layout mirrors the real tail:
    /// rows, `[merges],[0],[0]`, areas, "", patterns, border/color settings,
    /// `1,0,1,<formats>`, `<fonts>`, `0,<patterns>,0,<colors>`, tail.
    fn styled_text() -> String {
        // Format 1 (mask 4095 = bits 0..11):
        // font 0, 4 borders, border color 2, height 54, width 72,
        // horizontal 2 (centre), vertical 8 (centre), text color 0 (theme),
        // background 3 (red).
        // Format 2 (mask 1 = bit 0): font 1.
        let rows = concat!(
            "0,0,2,0,\r\n",
            "{16,1,{1,1,{\"ru\",\"Заголовок\"}},0},1,\r\n",
            "{0,1},\r\n",
            "1,0,1,0,\r\n",
            "{8,2,\"Текст\"},\r\n",
        );
        let pre_areas = concat!(
            "{1,{0,0,1,0,0}},\r\n",
            "{0},\r\n",
            "{0},\r\n",
            "{1,\"Шапка\",{1,{1,-1,0,-1,0,00000000-0000-0000-0000-000000000000},0}},\r\n",
        );
        let formats = concat!(
            "1,0,1,2,\r\n",
            "{4095,0,1,1,1,1,2,54,72,2,8,0,3},\r\n",
            "{1,1},\r\n",
        );
        let fonts = concat!(
            "2,\r\n",
            "{7,0,575,100,0,0,0,700,0,0,0,0,0,0,0,0,\"Arial\",1,100},\r\n",
            "{7,0,575,90,0,0,0,400,1,1,0,0,0,0,0,0,\"Times New Roman\",1,100},\r\n",
        );
        let tail = concat!(
            "0,0,0,4,\r\n",
            "{3,3,{-1}},{3,3,{-3}},{3,0,{65280}},{3,0,{255}},\r\n",
            "0,0,0,\"\",0,\r\n",
            "{3,0,0,100,1,1,0,1,1,0,0,0,0,0,0,0,0,0,0,0,0,\"\",0,0,0,0,0,0,0},\r\n",
            "{0},0,0,0,1,0,0\r\n",
        );
        format!("{{{}{}{}{}{}}}", rows, pre_areas, formats, fonts, tail)
    }

    #[test]
    fn parses_formats_fonts_colors_merges_and_dimensions() {
        let tpl = parse_mxl_text(&styled_text()).expect("parse styled");
        assert_eq!(tpl.rows.len(), 2);
        assert_eq!(tpl.rows[0].cells.len(), 2);
        // First cell column comes from the pair, not hard-coded 0.
        assert_eq!(tpl.rows[0].cells[0].col, 0);
        assert_eq!(tpl.rows[0].cells[1].col, 1);
        assert_eq!(tpl.rows[1].cells[0].col, 0);

        // Formats.
        assert_eq!(tpl.formats.len(), 2);
        let f1 = &tpl.formats[0];
        assert_eq!(f1.mask, 4095);
        assert_eq!(f1.font, Some(0));
        assert_eq!((f1.border_left, f1.border_top, f1.border_right, f1.border_bottom), (Some(1), Some(1), Some(1), Some(1)));
        assert_eq!(f1.border_color, Some(2));
        assert_eq!(f1.row_height, Some(54));
        assert_eq!(f1.column_width, Some(72));
        assert_eq!(f1.horizontal, Some(2));
        assert_eq!(f1.vertical, Some(8));
        assert_eq!(f1.text_color, Some(0));
        assert_eq!(f1.background, Some(3));
        assert_eq!(f1.raw(23), None);

        // Fonts.
        assert_eq!(tpl.fonts.len(), 2);
        assert_eq!(tpl.fonts[0].name, "Arial");
        assert_eq!(tpl.fonts[0].size_pt(), 10.0);
        assert!(tpl.fonts[0].bold());
        assert!(!tpl.fonts[0].italic);
        assert_eq!(tpl.fonts[1].name, "Times New Roman");
        assert!(!tpl.fonts[1].bold());
        assert!(tpl.fonts[1].italic);
        assert!(tpl.fonts[1].underline);

        // Palette: index 0/1 are theme colours, 2 is green, 3 is red.
        assert_eq!(tpl.colors.len(), 4);
        assert_eq!(tpl.colors[2].rgb(), Some([0, 255, 0]));
        assert_eq!(tpl.colors[3].rgb(), Some([255, 0, 0]));
        assert_eq!(tpl.colors[3].css().as_deref(), Some("#ff0000"));
        assert!(tpl.colors[0].rgb().is_none());

        // Merged range and dimensions.
        assert_eq!(tpl.merged_ranges().len(), 1);
        let m = tpl.merged_ranges()[0];
        assert_eq!((m.col_start, m.row_start, m.col_end, m.row_end), (0, 0, 1, 0));
        assert!(tpl.merge_at(0, 1).is_some());
        assert!(tpl.merge_at(1, 0).is_none());
        assert_eq!(tpl.column_widths.get(&0), Some(&72));
        assert_eq!(tpl.row_heights.get(&0), Some(&54));

        // Resolved cell style.
        let style = tpl.cell_style(&tpl.rows[0].cells[0]).expect("style");
        assert_eq!(style.font_name.as_deref(), Some("Arial"));
        assert!(style.bold);
        assert_eq!(style.text_color, None); // theme colour stays unresolved
        assert_eq!(style.background, Some([255, 0, 0]));
        assert_eq!(style.border_color, Some([0, 255, 0]));
        assert_eq!(style.horizontal, Some(MxlHAlign::Center));
        assert_eq!(style.vertical, Some(MxlVAlign::Center));
        let css = style.css();
        assert!(css.contains("font-family:'Arial', sans-serif"));
        assert!(css.contains("font-size:10pt"));
        assert!(css.contains("font-weight:700"));
        assert!(css.contains("background-color:#ff0000"));
        assert!(css.contains("text-align:center"));
        assert!(css.contains("border-left:1px solid #00ff00"));

        let second = tpl.cell_style(&tpl.rows[1].cells[0]).expect("style 2");
        let css2 = second.css();
        assert!(css2.contains("font-style:italic"));
        assert!(css2.contains("text-decoration:underline"));
        assert!(!css2.contains("font-weight:700"));
    }

    #[test]
    fn html_renders_merges_styles_and_dimensions() {
        let tpl = parse_mxl_text(&styled_text()).expect("parse styled");
        let mut params = MxlParams::new();
        params.insert("X".into(), "Y".into());
        let html = tpl.render_html("Шапка", &params, "Печать").unwrap();
        assert!(html.contains("<title>Печать</title>"));
        assert!(html.contains("colspan=\"2\""));
        assert!(html.contains("background-color:#ff0000"));
        assert!(html.contains("font-weight:700"));
        assert!(html.contains("text-align:center"));
        assert!(html.contains("width:7.2mm"));
        assert!(html.contains("height:5.4mm"));
        // Merged cell text appears once; the covered cell is not emitted.
        assert_eq!(html.matches("Заголовок").count(), 1);

        // Whole-template render works too.
        let all = tpl.render_all_html(&params, "Всё");
        assert!(all.contains("Текст"));
        assert!(all.contains("font-style:italic"));
    }

    #[test]
    fn first_cell_column_is_not_forced_to_zero() {
        let text = concat!(
            "{0,0,2,3,\r\n",
            "{8,1,\"A\"},5,\r\n",
            "{8,1,\"B\"}}\r\n",
        );
        let tpl = parse_mxl_text(text).expect("parse");
        assert_eq!(tpl.rows.len(), 1);
        assert_eq!(tpl.rows[0].cells.iter().map(|c| c.col).collect::<Vec<_>>(), vec![3, 5]);
        // render_text compacts empty columns (existing behaviour).
        let rendered = tpl.render_text("", &MxlParams::new()).unwrap();
        assert_eq!(rendered, "A\tB");
    }

    #[test]
    fn empty_rows_inside_stream_are_preserved() {
        // Row 0 has one cell, row 1 is empty (count 0), row 2 has a cell.
        let text = concat!(
            "{0,0,1,0,\r\n{8,1,\"Верх\"},\r\n",
            "1,0,0,\r\n",
            "2,0,1,0,\r\n{8,1,\"Низ\"}}\r\n",
        );
        let tpl = parse_mxl_text(text).expect("parse");
        assert_eq!(tpl.rows.len(), 3);
        assert_eq!(tpl.rows[1].index, 1);
        assert!(tpl.rows[1].cells.is_empty());
        let rendered = tpl.render_text("", &MxlParams::new()).unwrap();
        assert_eq!(rendered, "Верх\r\n\r\nНиз");
    }

    #[test]
    fn malformed_or_truncated_format_tables_do_not_panic() {
        // Format count promises more records than exist.
        let truncated = concat!(
            "{0,0,1,0,\r\n{8,1,\"Текст\"},\r\n",
            "{0},\r\n",
            "1,0,1,5,\r\n{1,0}}\r\n"
        );
        let tpl = parse_mxl_text(truncated).expect("tolerant parse");
        assert_eq!(tpl.rows.len(), 1);
        assert!(tpl.formats.is_empty());
        assert!(tpl.merged_ranges().is_empty());

        // Garbage palette entries and a malformed font record.
        let garbage = concat!(
            "{0,0,1,0,\r\n{8,1,\"Текст\"},\r\n",
            "{0},\r\n",
            "1,0,1,1,\r\n{1,0},\r\n",
            "1,\r\n{7},\r\n",
            "0,1,\r\n{\"bad\"},0,2,\r\n{3,0,{\"x\"}},{3,7,{1}}}\r\n"
        );
        let tpl = parse_mxl_text(garbage).expect("tolerant parse");
        assert_eq!(tpl.rows.len(), 1);
        assert_eq!(tpl.formats.len(), 1);
        assert_eq!(tpl.fonts.len(), 1);
        assert_eq!(tpl.number_formats, vec!["bad".to_string()]);
        assert_eq!(tpl.colors.len(), 2);
        assert!(tpl.colors.iter().any(|c| c.rgb().is_none()));
        // HTML render must not panic either.
        let html = tpl.render_html("", &MxlParams::new(), "x").unwrap();
        assert!(html.contains("Текст"));
    }

    #[test]
    fn column_area_limits_cells_and_html() {
        let text = concat!(
            "{0,0,3,0,\r\n",
            "{8,1,\"A\"},1,\r\n",
            "{8,1,\"B\"},2,\r\n",
            "{8,1,\"C\"},\r\n",
            "{0},{0},{0},\r\n",
            "{2,\"Колонка1\",{1,{1,1,-1,1,-1,00000000-0000-0000-0000-000000000000},0},",
            "\"Колонка2\",{1,{1,2,-1,2,-1,00000000-0000-0000-0000-000000000000},0}}}\r\n",
        );
        let tpl = parse_mxl_text(text).expect("parse");
        assert_eq!(tpl.area_names(), vec!["Колонка1", "Колонка2"]);
        assert_eq!(tpl.render_text("Колонка1", &MxlParams::new()).unwrap(), "B");
        assert_eq!(tpl.render_text("Колонка2", &MxlParams::new()).unwrap(), "C");
        let html = tpl.render_html("Колонка1", &MxlParams::new(), "").unwrap();
        assert!(html.contains(">B</td>"));
        assert!(!html.contains(">A</td>"));
        assert!(!html.contains(">C</td>"));
    }

    fn numbered_text() -> String {
        let rows = concat!(
            "0,0,3,0,\r\n",
            "{2,1,{\"N\",1234.5}},1,\r\n",
            "{2,2,{\"N\",-50}},2,\r\n",
            "{2,3,{\"N\",0.5}},\r\n",
            "1,0,2,0,\r\n",
            "{2,4,{\"N\",0.25}},1,\r\n",
            "{16,5,{1,1,{\"ru\",\"[Сумма]\"}},0},\r\n",
        );
        let pre_areas = concat!(
            "{0},\r\n",
            "{0},\r\n",
            "{0},\r\n",
            "{1,\"Данные\",{1,{1,-1,0,-1,-1,00000000-0000-0000-0000-000000000000},0}},\r\n",
        );
        // Five format records all setting bit 23 (number-format index).
        let formats = concat!(
            "1,0,1,5,\r\n",
            "{8388608,0},\r\n",
            "{8388608,1},\r\n",
            "{8388608,2},\r\n",
            "{8388608,3},\r\n",
            "{8388608,4},\r\n",
        );
        let fonts = "0,\r\n";
        let tail = concat!(
            "0,5,\r\n",
            "{\"Pattern\",{\"N\",17,2,1}},\r\n",
            "{\"Pattern\",{\"N\",12,0,0}},\r\n",
            "{\"Pattern\",{\"N\",10,2,0}},\r\n",
            "{\"Pattern\",{\"0.00%\"}},\r\n",
            "{\"Pattern\",{\"0000\"}},\r\n",
            "0,\r\n",
            "2,\r\n",
            "{3,0,{65280}},{3,0,255},\r\n",
            "0,0,0,\"\",0,\r\n",
            "{3,0,0,100,1,1,0,1,1,0,0,0,0,0,0,0,0,0,0,0,0,\"\",0,0,0,0,0,0,0},\r\n",
            "{0},0,0,0,1,0,0\r\n",
        );
        format!("{{{}{}{}{}{}}}", rows, pre_areas, formats, fonts, tail)
    }

    #[test]
    fn converges_number_format_descriptors_and_modeled_masks() {
        assert_eq!(
            MxlNumberFormat::parse("N:17:2:1"),
            MxlNumberFormat::Number {
                digits: 17,
                precision: Some(2),
                flag: 1
            }
        );
        assert_eq!(
            MxlNumberFormat::parse("N"),
            MxlNumberFormat::Number {
                digits: 0,
                precision: None,
                flag: 0
            }
        );
        assert!(matches!(
            MxlNumberFormat::parse("S:20:1"),
            MxlNumberFormat::Text {
                length: Some(20),
                flag: 1
            }
        ));
        assert_eq!(
            MxlNumberFormat::parse("D:D"),
            MxlNumberFormat::Date("D".into())
        );
        assert!(matches!(
            MxlNumberFormat::parse("bad"),
            MxlNumberFormat::Unknown(_)
        ));

        let grouped = MxlNumberFormat::parse("N:17:2:1");
        assert_eq!(grouped.format_number(1234.5).as_deref(), Some("1 234,50"));
        assert_eq!(
            grouped.format_number(-1234567.891).as_deref(),
            Some("-1 234 567,89")
        );
        assert_eq!(grouped.format_number(0.0).as_deref(), Some("0,00"));

        let plain = MxlNumberFormat::parse("N:17:2:0");
        assert_eq!(plain.format_number(1234.5).as_deref(), Some("1234,50"));
        assert_eq!(plain.format_number(-12.0).as_deref(), Some("-12,00"));

        let integer = MxlNumberFormat::parse("N:12:0:0");
        assert_eq!(integer.format_number(-50.0).as_deref(), Some("-50"));
        assert_eq!(integer.format_number(0.6).as_deref(), Some("1"));

        let general = MxlNumberFormat::parse("N");
        assert_eq!(general.format_number(12.5).as_deref(), Some("12,5"));
        assert_eq!(general.format_number(12.0).as_deref(), Some("12"));

        // Modeled Excel-like mask fallbacks (separators normalized to 1C).
        let mask = MxlNumberFormat::parse("#,##0.00");
        assert_eq!(mask.format_number(1234.5).as_deref(), Some("1 234,50"));
        assert_eq!(mask.format_number(-1234.5).as_deref(), Some("-1 234,50"));

        let neg = MxlNumberFormat::parse("#,##0.00;(#,##0.00);—");
        assert_eq!(neg.format_number(-1234.5).as_deref(), Some("(1 234,50)"));
        assert_eq!(neg.format_number(0.0).as_deref(), Some("—"));

        let pct = MxlNumberFormat::parse("0.00%");
        assert_eq!(pct.format_number(0.1234).as_deref(), Some("12,34%"));
        assert_eq!(pct.format_number(-0.05).as_deref(), Some("-5,00%"));

        let zero = MxlNumberFormat::parse("0000");
        assert_eq!(zero.format_number(42.0).as_deref(), Some("0042"));
        let zero_frac = MxlNumberFormat::parse("0000.0#");
        assert_eq!(zero_frac.format_number(4.2).as_deref(), Some("0004,2"));

        let rub = MxlNumberFormat::parse("0.00\" ₽\"");
        assert_eq!(rub.format_number(1234.5).as_deref(), Some("1234,50 ₽"));
        let currency = MxlNumberFormat::parse("[$₽-419]#,##0.00");
        assert_eq!(currency.format_number(1234.5).as_deref(), Some("₽1 234,50"));

        // Non-numeric patterns and non-finite values never produce output.
        assert_eq!(MxlNumberFormat::parse("S:20:1").format_number(1.0), None);
        assert_eq!(grouped.format_number(f64::NAN), None);
    }

    #[test]
    fn renders_number_formats_in_text_html_report_table_and_exports() {
        let tpl = parse_mxl_text(&numbered_text()).expect("parse numbered");
        assert_eq!(tpl.number_formats.len(), 5);
        assert_eq!(tpl.rows[0].cells[0].number.as_deref(), Some(&1234.5));
        let mut params = MxlParams::new();
        params.insert("Сумма".into(), "42".into());

        let text = tpl.render_text("", &params).unwrap();
        assert_eq!(text, "1 234,50\t-50\t0,50\r\n25,00%\t0042");

        let html = tpl.render_html("", &params, "Форма").unwrap();
        assert!(html.contains(">1 234,50</td>"));
        assert!(html.contains(">-50</td>"));
        assert!(html.contains(">25,00%</td>"));
        assert!(html.contains(">0042</td>"));

        let table = tpl.to_report_table("Данные", &params).unwrap();
        assert_eq!(table.rows.len(), 2);
        assert_eq!(table.rows[0], vec!["1 234,50", "-50", "0,50"]);
        assert_eq!(table.rows[1], vec!["25,00%", "0042", ""]);

        let csv = tpl.to_csv("", &params).unwrap();
        assert!(csv.starts_with(crate::report::UTF8_BOM));
        assert!(csv.contains("1 234,50"));
        assert!(csv.contains("0042"));

        let xml = tpl.to_spreadsheet_xml("", &params, "Лист:1").unwrap();
        assert!(xml.contains("<?mso-application progid=\"Excel.Sheet\"?>"));
        assert!(xml.contains("<Worksheet ss:Name=\"Лист_1\">"));
        assert!(xml.contains("<Data ss:Type=\"String\">1 234,50</Data>"));
        assert!(xml.contains("<Data ss:Type=\"String\">0042</Data>"));

        let dir = std::env::temp_dir().join(format!(
            "remove1c_mxl_export_{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let xml_path = dir.join("mxl.xml");
        tpl.save_spreadsheet_xml("", &params, "Лист:1", &xml_path)
            .unwrap();
        assert_eq!(std::fs::read_to_string(&xml_path).unwrap(), xml);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn picture_cells_render_alt_text_or_placeholder_without_panicking() {
        let rows = concat!(
            "0,0,3,0,\r\n",
            "{64,1},1,\r\n",
            "{4,2,\"Логотип\"},2,\r\n",
            "{4,2,\"#ref\"},\r\n",
        );
        let areas = concat!(
            "{0},{0},{0},\r\n",
            "{1,\"Картинки\",{1,{1,-1,0,-1,0,00000000-0000-0000-0000-000000000000},0}}\r\n",
        );
        let text = format!("{{{}{}}}", rows, areas);
        let tpl = parse_mxl_text(&text).expect("parse pictures");
        assert_eq!(tpl.rows.len(), 1);
        let cells = &tpl.rows[0].cells;
        assert_eq!(cells.len(), 3);
        assert!(cells.iter().all(|c| c.kind == MxlCellKind::Picture));
        assert_eq!(cells[0].text, "");
        assert_eq!(cells[1].text, "Логотип");
        assert_eq!(cells[2].text, "");

        let rendered = tpl.render_text("", &MxlParams::new()).unwrap();
        assert_eq!(
            rendered,
            format!("{}\tЛоготип\t{}", PICTURE_PLACEHOLDER, PICTURE_PLACEHOLDER)
        );
        let html = tpl.render_html("", &MxlParams::new(), "Рисунки").unwrap();
        assert!(html.contains("Логотип"));
        assert!(html.contains(PICTURE_PLACEHOLDER));
        assert!(!html.contains("#ref"));
        let table = tpl.to_report_table("Картинки", &MxlParams::new()).unwrap();
        assert_eq!(table.rows[0][0], PICTURE_PLACEHOLDER);
        assert_eq!(table.rows[0][1], "Логотип");
    }

    #[test]
    fn resolves_modeled_palette_and_theme_colours_and_keeps_unknown_safe() {
        assert_eq!(MxlColor::Theme(-1, None).resolved_rgb(), Some([0, 0, 0]));
        assert_eq!(
            MxlColor::Theme(-3, Some("x".into())).resolved_rgb(),
            Some([255, 255, 255])
        );
        assert_eq!(MxlColor::Theme(-10, None).resolved_rgb(), None);
        assert_eq!(MxlColor::Palette(0).resolved_rgb(), Some([0, 0, 0]));
        assert_eq!(MxlColor::Palette(10).resolved_rgb(), Some([255, 0, 0]));
        assert_eq!(MxlColor::Palette(119).resolved_rgb(), None);
        assert_eq!(MxlColor::Palette(119).resolved_css(), None);
        assert_eq!(MxlColor::Palette(143).resolved_css(), None);
        assert_eq!(
            MxlColor::Rgb(1, 2, 3).resolved_css().as_deref(),
            Some("#010203")
        );
        // Backwards-compatible rgb() still only resolves explicit RGB.
        assert_eq!(MxlColor::Palette(0).rgb(), None);
        assert_eq!(MxlColor::Theme(-1, None).rgb(), None);

        let tpl = parse_mxl_text(&styled_text()).expect("parse styled");
        let cell = &tpl.rows[0].cells[0];
        let legacy = tpl.cell_style(cell).unwrap();
        assert_eq!(legacy.text_color, None);
        let resolved = tpl.cell_style_resolved(cell).unwrap();
        assert_eq!(resolved.text_color, Some([0, 0, 0]));
        let html = tpl.render_html("", &MxlParams::new(), "x").unwrap();
        assert!(html.contains("color:#000000"));
    }

    fn repeated_cell_text_and_parameters_share_storage() {
        // Two cells with identical text "A" and two parameter cells with the
        // same parameter name; parse must intern both pairs.
        let text = concat!(
            "{8,1,11,{0},0,1,2,1,0,0,1,0,",
            "0,0,3,0,{8,1,\"A\"},1,{8,1,\"A\"},2,{0,0},3,",
            "1,0,1,0,{24,1,\"P\",{1,1,{\"ru\",\"\"}},0},",
            "{0},{0},{0},",
            "{1,\"Area\",{1,{1,-1,0,-1,0,00000000-0000-0000-0000-000000000000},0}}}"
        );
        let tpl = parse_mxl_text(text).expect("parse intern sample");
        assert_eq!(tpl.rows.len(), 2);
        let row0 = &tpl.rows[0].cells;
        assert_eq!(row0[0].text, "A");
        assert!(row0[0].text.ptr_eq(&row0[1].text));
        let row1 = &tpl.rows[1].cells;
        assert_eq!(row1[0].parameter.as_deref(), Some("P"));
        // Interning deduplicates identical strings; distinct strings stay
        // distinct.
        let mut pool = StringPool::new();
        let a1 = pool.intern("same".to_string());
        let a2 = pool.intern("same".to_string());
        let b = pool.intern("other".to_string());
        assert!(a1.ptr_eq(&a2));
        assert!(!a1.ptr_eq(&b));
        assert_eq!(a1, "same");
        assert_eq!(b.as_str(), "other");
        // Empty strings share the single static allocation.
        let e1 = pool.intern(String::new());
        let e2 = MxlString::default();
        assert!(e1.ptr_eq(&e2));
        assert_eq!(e1.as_str(), "");
        // Compact layout guarantees (W27-13): cell 56, format 136 bytes.
        assert!(size_of::<MxlCell>() <= 64, "cell size {}", size_of::<MxlCell>());
        assert!(size_of::<MxlFormat>() <= 144, "format size {}", size_of::<MxlFormat>());
    }

    #[test]
    fn lazy_template_decodes_on_demand_and_matches_eager() {
        let text = sample_text();
        let mut bytes = b"MOXCEL".to_vec();
        bytes.extend_from_slice(&[0, 8, 0, 1, 0, 11, 0]);
        bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
        bytes.extend_from_slice(text.as_bytes());
        let compressed = crate::storage::deflate::encode_best(&bytes);

        let eager = parse_mxl(&bytes).expect("eager");
        let mut lazy = parse_mxl_lazy_owned(compressed.clone()).expect("lazy compressed");
        assert!(lazy.is_lazy());
        assert!(!lazy.is_materialized());
        assert_eq!(lazy.lazy_source_len(), Some(compressed.len()));
        // Public decoded collections stay empty until materialization.
        assert!(lazy.rows.is_empty());
        // All methods transparently decode and memoize.
        assert_eq!(lazy.area_names(), eager.area_names());
        assert_eq!(lazy.rows.len(), 0, "method access uses decoded view");
        assert!(lazy.is_materialized());
        assert_eq!(lazy.decoded().rows.len(), 3);
        assert_eq!(lazy.decoded(), &eager);
        assert_eq!(lazy, eager);
        let mut params = MxlParams::new();
        params.insert("Организация".into(), "ООО Ромашка".into());
        params.insert("ДатаДокумента".into(), "21.12.2026".into());
        assert_eq!(lazy.render_text("", &params), eager.render_text("", &params));
        assert_eq!(lazy.parameters(""), eager.parameters(""));

        // Clones share the lazy source and its memoized decode cache.
        let mut clone = parse_mxl_lazy_owned(compressed).expect("lazy clone source");
        let shared = clone.clone();
        assert!(!clone.is_materialized());
        let _ = clone.decoded();
        assert!(clone.is_materialized());
        assert!(shared.is_materialized());
        assert_eq!(shared.decoded().rows.len(), 3);

        // Uncompressed MOXCEL and plain borrowed slices are accepted too.
        let plain = parse_mxl_lazy(&bytes).expect("lazy plain");
        assert!(plain.is_lazy());
        assert_eq!(plain.decoded(), &eager);
        assert_eq!(parse_mxl_lazy(&bytes[..4]), None);
        assert!(parse_mxl_lazy_owned(b"not a template".to_vec()).is_none());
        let mut plain_non_mxl = crate::storage::deflate::encode_best(b"plain text");
        assert!(parse_mxl_lazy_owned(std::mem::take(&mut plain_non_mxl)).is_none());
    }

    #[test]
    fn malformed_lazy_template_fails_closed_without_panicking() {
        let mut bytes = b"MOXCEL".to_vec();
        bytes.extend_from_slice(&[0, 8, 0, 1, 0, 11, 0]);
        bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
        bytes.extend_from_slice(b"not valid v8 text {");
        let lazy = parse_mxl_lazy_owned(bytes).expect("header accepted lazily");
        assert!(lazy.is_lazy());
        // Decoding fails gracefully: empty view, empty renders, no panic.
        assert!(lazy.decoded().rows.is_empty());
        assert!(lazy.is_materialized());
        assert!(lazy.area_names().is_empty());
        assert!(lazy.render_all_text(&MxlParams::new()).is_empty());
        assert!(lazy.render_text("", &MxlParams::new()).unwrap().is_empty());
        assert_eq!(lazy, MxlTemplate::default());
    }

    #[test]
    fn real_accounting_base_mxl_numbers_and_pictures_parse_safely() {
        let enabled = std::env::var("REMOVE1C_REAL_BASE_TEST")
            .map(|v| v == "1")
            .unwrap_or(false);
        if !enabled {
            return;
        }
        let path = std::path::Path::new(r"C:\Users\victor\Documents\AccBase\1Cv8.1CD");
        if !path.exists() {
            return;
        }
        let file = crate::storage::Cd1File::open(path).expect("open AccBase");
        let entries = crate::meta::loader::load_config_entries(&file).expect("CONFIG entries");
        let mut parsed = 0usize;
        let mut with_number_formats = 0usize;
        let mut with_pictures = 0usize;
        let mut saw_structured_n = false;
        for entry in &entries {
            let Ok(decoded) = crate::storage::deflate::inflate_raw(&entry.data) else {
                continue;
            };
            if !decoded.starts_with(b"MOXCEL") {
                continue;
            }
            let tpl = parse_mxl(&decoded).expect("parse real MXL");
            if parsed < 5 {
                let lazy = parse_mxl_lazy_owned(entry.data.clone()).expect("lazy real MXL");
                assert!(lazy.is_lazy());
                assert_eq!(lazy.decoded(), &tpl);
            }
            parsed += 1;
            if tpl
                .number_formats
                .iter()
                .any(|p| MxlNumberFormat::parse(p).is_numeric())
            {
                with_number_formats += 1;
            }
            if tpl
                .number_formats
                .iter()
                .any(|p| p.starts_with("N:") || p.starts_with("N"))
            {
                saw_structured_n = true;
            }
            if tpl
                .rows
                .iter()
                .any(|r| r.cells.iter().any(|c| c.kind == MxlCellKind::Picture))
            {
                with_pictures += 1;
            }
            if parsed <= 20 {
                let _ = tpl.render_all_text(&MxlParams::new());
                let _ = tpl.render_all_html(&MxlParams::new(), "real");
            }
            if parsed >= 300 {
                break;
            }
        }
        assert!(parsed > 0, "no real MXL templates scanned");
        assert!(with_number_formats > 0, "expected real number formats");
        assert!(saw_structured_n, "expected structured N patterns");
        let _ = with_pictures;
    }
}
