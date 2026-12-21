//! Spreadsheet template (макет, `MOXCEL` / MXL) decoding and rendering.
//!
//! A real MXL resource decoded from a `CONFIG` file store starts with a short
//! `MOXCEL` binary prefix followed by a UTF-8 BOM and the same V8 JSON-like
//! text used by other 1C metadata. The root value is a flat structure:
//!
//! * document settings (version, locale, page size, ...);
//! * a flat stream of *row records*: four integers
//!   `(row coordinate, first column, cell count, flags)`, then the cell of the
//!   first column and `count - 1` `(column index, cell)` pairs;
//! * a list of named areas `{count, name, spec, name, spec, ...}`, where the
//!   spec references a row range (and optionally a column range);
//! * trailing settings (column widths, formats, ...).
//!
//! A cell is a list `{type, format_index, value, ...}`. Types observed in real
//! configurations (UATPro 2.2):
//!
//! * `0` — empty cell (`{0, format}`);
//! * `2` — literal number or boolean (`{"N", 12}`, `{"B", 0}`);
//! * `8` — plain single-language string;
//! * `16` — localized string(s) `{1, n, {"ru", "..."}, ...}` (the common form
//!   used by printed forms, including `[Параметр]` placeholders);
//! * `20` — parameter / choice cell with a localized presentation;
//! * `24` — template parameter cell (`"ИмяПараметра"` + default presentation);
//! * `48` / `56` — active field / lookup cell with a localized title;
//! * `64` — picture.
//!
//! The decoder is intentionally tolerant: unknown cell types and area shapes
//! are skipped rather than causing panics, while non-MOXCEL or malformed
//! payloads return a readable error.

use crate::meta::loader::{parse_v8_json, V8Value};
use crate::report::{escape_html, ReportTable};
use std::collections::{BTreeMap, BTreeSet};

/// Parameter values for template rendering (name -> presentation string).
pub type MxlParams = BTreeMap<String, String>;

/// A decoded spreadsheet template.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MxlTemplate {
    pub areas: Vec<MxlArea>,
    pub rows: Vec<MxlRow>,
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
#[derive(Debug, Clone, Default, PartialEq, Eq)]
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MxlCell {
    /// Column index (0-based).
    pub col: usize,
    /// Presentation text; parameter placeholders stay as `[ИмяПараметра]`.
    pub text: String,
    pub kind: MxlCellKind,
    /// Format record index referenced by the cell.
    pub format: usize,
    /// Parameter name for `Parameter` cells (type 24/20), if any.
    pub parameter: Option<String>,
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
        if let Some(p) = &self.parameter {
            if let Some(value) = lookup_param(params, p) {
                return value.to_string();
            }
        }
        substitute_parameters(&self.text, params)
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

/// Parses the already-decoded V8 value of an MXL template.
pub fn parse_mxl_value(value: &V8Value) -> Result<MxlTemplate, String> {
    let root = value
        .as_list()
        .ok_or_else(|| "MXL-макет: корневое значение не является списком".to_string())?;
    let mut template = MxlTemplate::default();
    if let Some((start, end)) = detect_row_stream(root) {
        let mut pos = start;
        while pos < end {
            let coord = int_of(&root[pos]).unwrap_or(0).max(0) as usize;
            let count = int_of(&root[pos + 2]).unwrap_or(0).max(0) as usize;
            let rec_len = 2 * count + 3;
            let mut cells = Vec::with_capacity(count);
            if let Some(cell) = parse_cell(0, &root[pos + 4]) {
                cells.push(cell);
            }
            let mut p = pos + 5;
            let mut col_hint = 1usize;
            while p + 1 < pos + rec_len && p + 1 < root.len() {
                let col = int_of(&root[p])
                    .filter(|c| *c >= 0)
                    .map(|c| c as usize)
                    .unwrap_or(col_hint);
                col_hint = col.saturating_add(1);
                if let Some(cell) = parse_cell(col, &root[p + 1]) {
                    cells.push(cell);
                }
                p += 2;
            }
            cells.sort_by_key(|c| c.col);
            template.rows.push(MxlRow { index: coord, cells });
            pos += rec_len;
        }
        template.rows.sort_by_key(|r| r.index);
    }
    template.areas = parse_areas(root);
    Ok(template)
}

/// Extracts named areas from the root lists `{count, name, spec, ...}`.
fn parse_areas(root: &[V8Value]) -> Vec<MxlArea> {
    let mut areas = Vec::new();
    for item in root {
        let Some(list) = item.as_list() else {
            continue;
        };
        let Some(count) = list.first().and_then(int_of) else {
            continue;
        };
        if count < 1 || list.len() != (1 + 2 * count as usize) {
            continue;
        }
        let mut valid = true;
        for i in 0..count as usize {
            if !matches!(list.get(1 + 2 * i), Some(V8Value::Str(_)))
                || !matches!(list.get(2 + 2 * i), Some(V8Value::List(_)))
            {
                valid = false;
                break;
            }
        }
        if !valid {
            continue;
        }
        for i in 0..count as usize {
            let name = list[1 + 2 * i].as_str().unwrap_or("").trim().to_string();
            if name.is_empty() {
                continue;
            }
            if let Some(area) = parse_area_spec(&name, &list[2 + 2 * i]) {
                if !areas.iter().any(|a: &MxlArea| a.name.to_lowercase() == area.name.to_lowercase()) {
                    areas.push(area);
                }
            }
        }
    }
    areas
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

/// Finds the longest valid flat row-record stream in the root list.
fn detect_row_stream(root: &[V8Value]) -> Option<(usize, usize)> {
    if root.len() < 5 {
        return None;
    }
    let mut best: Option<(usize, usize, usize)> = None;
    for candidate in 0..root.len().saturating_sub(4) {
        let Some(coord) = int_of(&root[candidate]) else {
            continue;
        };
        if coord != 0 {
            continue;
        }
        let mut rows = 0usize;
        let mut previous = -1i64;
        let mut pos = candidate;
        while pos + 4 <= root.len() {
            let Some(row_coord) = int_of(&root[pos]) else { break };
            let Some(_first_col) = int_of(&root[pos + 1]) else { break };
            let Some(cell_count) = int_of(&root[pos + 2]) else { break };
            let Some(_flags) = int_of(&root[pos + 3]) else { break };
            if row_coord <= previous || cell_count < 1 || cell_count > 1_000_000 {
                break;
            }
            let rec_len = 2 * cell_count as usize + 3;
            let Some(end) = pos.checked_add(rec_len) else { break };
            if end > root.len() || !matches!(root[pos + 4], V8Value::List(_)) {
                break;
            }
            let mut valid = true;
            for offset in 1..(rec_len - 4) {
                let expects_index = offset % 2 == 1;
                let is_list = matches!(root[pos + 4 + offset], V8Value::List(_));
                if expects_index == is_list {
                    valid = false;
                    break;
                }
                if expects_index && int_of(&root[pos + 4 + offset]).is_none() {
                    valid = false;
                    break;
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
            // Prefer a multi-row stream (the real data region) over an
            // accidental single record in the document settings; a single
            // valid row is still accepted for one-row templates.
            if rows >= 2 || best.is_none() {
                best = Some((candidate, pos, rows));
            }
        }
    }
    best.map(|(start, end, _)| (start, end))
}

fn parse_cell(col: usize, value: &V8Value) -> Option<MxlCell> {
    let list = value.as_list()?;
    let ty = list.first().and_then(int_of).unwrap_or(-1);
    let format = list.get(1).and_then(int_of).unwrap_or(0).max(0) as usize;
    let mut cell = MxlCell {
        col,
        text: String::new(),
        kind: MxlCellKind::Empty,
        format,
        parameter: None,
    };
    match ty {
        0 => {}
        2 => {
            let mut text = String::new();
            let mut kind = MxlCellKind::Number;
            if let Some(v) = list.get(2) {
                match v {
                    V8Value::List(parts) => {
                        let tag = parts.first().and_then(|x| x.as_str()).unwrap_or("");
                        let raw = parts.get(1);
                        if tag.eq_ignore_ascii_case("B") || tag.eq_ignore_ascii_case("BOOL") {
                            kind = MxlCellKind::Boolean;
                            text = match raw {
                                Some(V8Value::Bool(b)) => (if *b { "Да" } else { "Нет" }).to_string(),
                                Some(other) => {
                                    if int_of(other).unwrap_or(0) != 0 { "Да" } else { "Нет" }.to_string()
                                }
                                None => "Нет".to_string(),
                            };
                        } else if let Some(n) = raw.and_then(num_of) {
                            text = format_number(n);
                        } else if let Some(s) = raw.and_then(|x| x.as_str()) {
                            text = s.to_string();
                        }
                    }
                    other => {
                        kind = MxlCellKind::Text;
                        text = scalar_text(other);
                    }
                }
            }
            cell.kind = if text.is_empty() { MxlCellKind::Empty } else { kind };
            cell.text = text;
        }
        8 => {
            cell.kind = MxlCellKind::Text;
            cell.text = list.get(2).map(scalar_text).unwrap_or_default();
        }
        16 => {
            cell.kind = MxlCellKind::Text;
            cell.text = list.get(2).map(localized_text).unwrap_or_default();
        }
        20 => {
            cell.kind = MxlCellKind::Parameter;
            let mut param = None;
            if let Some(parts) = list.get(2).and_then(|v| v.as_list()) {
                if parts.len() >= 2 {
                    if let Some(s) = parts[1].as_str() {
                        param = Some(s.to_string());
                    }
                }
            }
            let default_text = list.get(3).map(localized_text).unwrap_or_default();
            cell.text = default_text;
            if let Some(p) = param {
                if cell.text.trim().is_empty() || cell.text == p {
                    cell.text = format!("[{}]", p);
                }
                cell.parameter = Some(p);
            }
        }
        24 => {
            cell.kind = MxlCellKind::Parameter;
            let param = list.get(2).map(scalar_text).unwrap_or_default();
            let default_text = list.get(3).map(localized_text).unwrap_or_default();
            cell.text = if default_text.trim().is_empty() {
                format!("[{}]", param)
            } else {
                default_text
            };
            if !param.trim().is_empty() {
                cell.parameter = Some(param.trim().to_string());
            }
        }
        48 | 56 => {
            cell.kind = MxlCellKind::Field;
            let title = list.get(2).map(localized_text).unwrap_or_default();
            let note = list.get(3).map(localized_text).unwrap_or_default();
            cell.text = if title.trim().is_empty() { note } else { title };
        }
        64 => {
            cell.kind = MxlCellKind::Picture;
            cell.text = list.get(2).map(scalar_text).unwrap_or_default();
        }
        _ => {
            cell.kind = MxlCellKind::Other;
            cell.text = list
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
    Some(cell)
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
    /// Names of named areas in metadata order.
    pub fn area_names(&self) -> Vec<&str> {
        self.areas.iter().map(|a| a.name.as_str()).collect()
    }

    /// Finds a named area (case-insensitive).
    pub fn area(&self, name: &str) -> Option<&MxlArea> {
        let want = name.trim().to_lowercase();
        self.areas.iter().find(|a| a.name.trim().to_lowercase() == want)
    }

    /// Highest row coordinate present in the template (0 for an empty one).
    pub fn max_row(&self) -> usize {
        self.rows.iter().map(|r| r.index).max().unwrap_or(0)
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
        if area.trim().is_empty() {
            return Ok(self.rows.iter().collect());
        }
        let a = self
            .area(area)
            .ok_or_else(|| format!("область макета не найдена: {}", area))?;
        let max = self.max_row();
        let start = a.row_start.min(max);
        let end = a.row_end.min(max);
        let (lo, hi) = if start <= end { (start, end) } else { (end, start) };
        let count = hi.saturating_sub(lo).saturating_add(1);
        if count > 100_000 {
            return Err(format!("область макета {} слишком большая ({} строк)", area, count));
        }
        let by_index: BTreeMap<usize, &MxlRow> =
            self.rows.iter().map(|r| (r.index, r)).collect();
        Ok((lo..=hi).filter_map(|idx| by_index.get(&idx).copied()).collect())
    }

    fn grid_from_rows(
        &self,
        rows: &[&MxlRow],
        area: Option<&MxlArea>,
        params: &MxlParams,
    ) -> Vec<Vec<String>> {
        // Render every cell first, then collect the columns that actually
        // contain something (plus an explicit area column range when present).
        let rendered: Vec<BTreeMap<usize, String>> = rows
            .iter()
            .map(|row| {
                row.cells
                    .iter()
                    .filter_map(|cell| {
                        let text = cell.render(params);
                        if text.is_empty() {
                            None
                        } else {
                            Some((cell.col, text))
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
        let rows = self.rows_in_area(area)?;
        let a = if area.trim().is_empty() { None } else { self.area(area) };
        Ok(self.grid_from_rows(&rows, a, params))
    }

    /// Renders the whole template into a grid.
    pub fn render_all(&self, params: &MxlParams) -> Vec<Vec<String>> {
        let rows: Vec<&MxlRow> = self.rows.iter().collect();
        self.grid_from_rows(&rows, None, params)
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

    /// Renders a named area as a standalone HTML document.
    pub fn render_html(
        &self,
        area: &str,
        params: &MxlParams,
        title: &str,
    ) -> Result<String, String> {
        let grid = self.render_rows(area, params)?;
        Ok(grid_to_html(&grid, title))
    }

    /// Renders the whole template as a standalone HTML document.
    pub fn render_all_html(&self, params: &MxlParams, title: &str) -> String {
        grid_to_html(&self.render_all(params), title)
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
}
