//! Reports and print forms (1C "Отчёты и печатные формы") slice 1.
//!
//! A [`Report`] pairs a data composition schema ([`CompositionSchema`]) with a
//! [`PrintTemplate`]. The template holds named areas of text with `{{Параметр}}`
//! placeholders; [`PrintTemplate::render`] substitutes values using the 1C
//! presentation rules ([`presentation`]) and [`PrintTemplate::render_rows`]
//! repeats an area for every row (for example the rows of a table section).
//!
//! [`Report::print`] executes the schema and renders one area line per result
//! row, mapping the composition columns onto the placeholders.
//!
//! For practical output, [`ReportTable`] converts a [`CompositionResult`] (or
//! rendered template rows) into text cells and exports them to CSV (UTF-8 BOM
//! and CRLF for Excel, RFC 4180 escaping) or a standalone HTML document with
//! escaped cells; [`ReportTable::save_csv`]/[`ReportTable::save_html`] and
//! [`Report::save_csv`]/[`Report::save_html`] write files.

use crate::core::{Db, Value};
use crate::query::dcs::{
    resolve_appearance, Appearance, AppearanceGrid, CompositionResult, CompositionSchema, Settings,
};
use crate::query::QueryError;
use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

/// UTF-8 byte order mark written at the start of CSV exports so Excel opens
/// Cyrillic text correctly.
pub const UTF8_BOM: &str = "\u{feff}";

/// Named text areas of a print form.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrintTemplate {
    areas: BTreeMap<String, String>,
}

impl PrintTemplate {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds (or replaces) an area.
    pub fn with_area(mut self, name: impl Into<String>, text: impl Into<String>) -> Self {
        self.areas.insert(name.into(), text.into());
        self
    }

    pub fn set_area(&mut self, name: impl Into<String>, text: impl Into<String>) {
        self.areas.insert(name.into(), text.into());
    }

    pub fn area(&self, name: &str) -> Option<&str> {
        self.areas.get(name).map(|s| s.as_str())
    }

    pub fn area_names(&self) -> Vec<&str> {
        self.areas.keys().map(|s| s.as_str()).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.areas.is_empty()
    }

    /// Renders `area` substituting `{{name}}` placeholders from `params`.
    ///
    /// Unknown parameters and an unterminated `{{` are errors.
    pub fn render(
        &self,
        area: &str,
        params: &BTreeMap<String, Value>,
    ) -> Result<String, PrintError> {
        let text = self
            .area(area)
            .ok_or_else(|| PrintError::UnknownArea(area.to_string()))?;
        render_text(area, text, params)
    }

    /// Renders `area` once per row; every row is a parameter map.
    pub fn render_rows(
        &self,
        area: &str,
        rows: &[BTreeMap<String, Value>],
    ) -> Result<Vec<String>, PrintError> {
        rows.iter().map(|row| self.render(area, row)).collect()
    }

    /// Renders `area` once per row into a single-column [`ReportTable`] (the
    /// column is named after the area), ready for CSV/HTML export.
    pub fn render_table(
        &self,
        area: &str,
        rows: &[BTreeMap<String, Value>],
    ) -> Result<ReportTable, PrintError> {
        let lines = self.render_rows(area, rows)?;
        Ok(ReportTable {
            columns: vec![area.to_string()],
            rows: lines.into_iter().map(|line| vec![line]).collect(),
        })
    }
}

fn render_text(
    area: &str,
    text: &str,
    params: &BTreeMap<String, Value>,
) -> Result<String, PrintError> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            return Err(PrintError::UnterminatedPlaceholder {
                area: area.to_string(),
                offset: text[..start].chars().count(),
            });
        };
        let name = after[..end].trim();
        match params.get(name) {
            Some(value) => out.push_str(&presentation(value)),
            None => {
                return Err(PrintError::UnknownParameter {
                    area: area.to_string(),
                    name: name.to_string(),
                })
            }
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

/// 1C presentation of a value as used in print forms and messages.
pub fn presentation(value: &Value) -> String {
    match value {
        Value::Undefined | Value::Null => String::new(),
        Value::Bool(true) => "Да".to_string(),
        Value::Bool(false) => "Нет".to_string(),
        Value::Number(n) => {
            if n.fract() == 0.0 && n.is_finite() {
                format!("{}", *n as i64)
            } else {
                format!("{}", n)
            }
        }
        Value::String(s) => s.clone(),
        Value::Date(d) => d.clone(),
        Value::Ref(r) => r.to_string(),
        other => format!("{:?}", other),
    }
}

/// Escapes text for HTML text content and attribute values.
pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

/// Escapes text for XML text nodes and attribute values (SpreadsheetML
/// export), dropping control characters that are illegal in XML 1.0.
pub fn escape_xml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() && !matches!(c, '\n' | '\r' | '\t') => {}
            other => out.push(other),
        }
    }
    out
}

/// Presentation of `value` honoring the appearance replacement text and the
/// modeled subset of the 1C format string (`Текст` / `Формат`):
/// - `Текст` replaces the displayed cell text completely;
/// - `Формат` supports number formats with `ЧДЦ=<n>`/`ЧД=<n>` decimal digits
///   (and `ЧРД=<c>` as the decimal separator) and date formats `ДФ=<pattern>`
///   with `dd`/`MM`/`yyyy`/`yy`/`HH`/`mm`/`ss`;
/// - any other format string falls back to the default [`presentation`].
pub fn appearance_value_text(value: &Value, appearance: &Appearance) -> String {
    if let Some(text) = &appearance.text {
        return text.clone();
    }
    match &appearance.format {
        Some(format) if !format.trim().is_empty() => format_presentation(value, format),
        _ => presentation(value),
    }
}

/// Applies a modeled subset of a 1C format string to `value`.
pub fn format_presentation(value: &Value, format: &str) -> String {
    let segments = split_format_segments(format);
    match value {
        Value::Number(number) if number.is_finite() => {
            let mut digits: Option<usize> = None;
            let mut decimal_separator: Option<char> = None;
            for segment in &segments {
                let Some((key, val)) = segment.split_once('=') else {
                    continue;
                };
                let key = key.trim().to_lowercase();
                let val = val.trim();
                match key.as_str() {
                    "чдц" | "чд" | "чдц=" | "нфдц" => {
                        if let Ok(parsed) = val.parse::<usize>() {
                            digits = Some(parsed.min(10));
                        }
                    }
                    "чрд" => {
                        decimal_separator = val.chars().next();
                    }
                    _ => {}
                }
            }
            if digits.is_none() && decimal_separator.is_none() {
                return presentation(value);
            }
            let mut out = match digits {
                Some(digits) => format!("{:.*}", digits, number),
                None => presentation(value),
            };
            if let Some(separator) = decimal_separator {
                out = out.replace('.', &separator.to_string());
            }
            out
        }
        Value::Date(_) => {
            for segment in &segments {
                let Some((key, val)) = segment.split_once('=') else {
                    continue;
                };
                if key.trim().to_lowercase() == "дф" {
                    let pattern = val.trim().trim_matches('"');
                    if let Some(formatted) =
                        format_date_with_pattern(&value.to_1c_string(), pattern)
                    {
                        return formatted;
                    }
                }
            }
            presentation(value)
        }
        _ => presentation(value),
    }
}

/// Splits a 1C format string into `;`-separated segments (respecting quoted
/// literals).
fn split_format_segments(format: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for ch in format.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                current.push(ch);
            }
            ';' if !quoted => {
                segments.push(current.trim().to_string());
                current.clear();
            }
            other => current.push(other),
        }
    }
    if !current.trim().is_empty() {
        segments.push(current.trim().to_string());
    }
    segments
}

/// Formats a `DD.MM.YYYY[ H:MM:SS]` date with an ASCII 1C date pattern
/// (`dd`, `MM`, `yyyy`, `yy`, `HH`, `mm`, `ss`). Returns `None` when the date
/// text cannot be split into date/time parts.
fn format_date_with_pattern(text: &str, pattern: &str) -> Option<String> {
    let trimmed = text.trim();
    let (date_part, time_part) = match trimmed.find(|c: char| c == ' ' || c == 'T') {
        Some(index) => (&trimmed[..index], &trimmed[index + 1..]),
        None => (trimmed, ""),
    };
    let date_numbers: Vec<&str> = date_part.split('.').collect();
    if date_numbers.len() != 3 {
        return None;
    }
    let day: u32 = date_numbers[0].parse().ok()?;
    let month: u32 = date_numbers[1].parse().ok()?;
    let year: u32 = date_numbers[2].parse().ok()?;
    let time_numbers: Vec<&str> = time_part.split(':').collect();
    let hour: u32 = time_numbers.first().and_then(|v| v.parse().ok()).unwrap_or(0);
    let minute: u32 = time_numbers.get(1).and_then(|v| v.parse().ok()).unwrap_or(0);
    let second: u32 = time_numbers.get(2).and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut out = String::new();
    let mut rest = pattern;
    while let Some(ch) = rest.chars().next() {
        let token = if rest.starts_with("yyyy") {
            Some((format!("{:04}", year), 4))
        } else if rest.starts_with("yy") {
            Some((format!("{:02}", year % 100), 2))
        } else if rest.starts_with("dd") {
            Some((format!("{:02}", day), 2))
        } else if rest.starts_with("MM") {
            Some((format!("{:02}", month), 2))
        } else if rest.starts_with("HH") {
            Some((format!("{:02}", hour), 2))
        } else if rest.starts_with("mm") {
            Some((format!("{:02}", minute), 2))
        } else if rest.starts_with("ss") {
            Some((format!("{:02}", second), 2))
        } else {
            None
        };
        match token {
            Some((text, consumed)) => {
                out.push_str(&text);
                rest = &rest[consumed..];
            }
            None => {
                out.push(ch);
                rest = &rest[ch.len_utf8()..];
            }
        }
    }
    Some(out)
}

/// Normalizes a parsed DCS color (`#RRGGBB`, `#RGB`, `#RRGGBBAA` or a plain
/// CSS color name) for safe inline HTML/CSS use; other values are ignored.
fn css_color(raw: &str) -> Option<String> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    if let Some(hex) = text.strip_prefix('#') {
        if matches!(hex.len(), 3 | 6 | 8) && hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(format!("#{}", hex.to_ascii_uppercase()));
        }
        return None;
    }
    if text.len() <= 24 && text.chars().all(|c| c.is_ascii_alphabetic()) {
        return Some(text.to_ascii_lowercase());
    }
    None
}

fn css_horizontal(align: &str) -> Option<&'static str> {
    match align.trim().to_lowercase().as_str() {
        "left" | "лево" => Some("left"),
        "center" | "центр" => Some("center"),
        "right" | "право" => Some("right"),
        "justify" | "поширине" => Some("justify"),
        _ => None,
    }
}

fn css_vertical(align: &str) -> Option<&'static str> {
    match align.trim().to_lowercase().as_str() {
        "top" | "верх" => Some("top"),
        "center" | "центр" | "middle" => Some("middle"),
        "bottom" | "низ" => Some("bottom"),
        _ => None,
    }
}

/// Inline CSS declarations for the formatting part of an [`Appearance`]
/// (colors, bold, italic, alignment; the replacement text/format are already
/// applied to cell texts and `hidden` is handled by the renderers).
pub fn appearance_css(appearance: &Appearance) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(color) = appearance.color.as_deref().and_then(css_color) {
        parts.push(format!("color:{}", color));
    }
    if let Some(background) = appearance.background.as_deref().and_then(css_color) {
        parts.push(format!("background-color:{}", background));
    }
    if appearance.bold == Some(true) {
        parts.push("font-weight:bold".to_string());
    }
    if appearance.italic == Some(true) {
        parts.push("font-style:italic".to_string());
    }
    if let Some(align) = appearance.horizontal_align.as_deref().and_then(css_horizontal) {
        parts.push(format!("text-align:{}", align));
    }
    if let Some(align) = appearance.vertical_align.as_deref().and_then(css_vertical) {
        parts.push(format!("vertical-align:{}", align));
    }
    parts.join(";")
}

/// Renders an HTML `<table>` fragment: the header row comes from `columns`
/// (omitted when empty) and body rows from `rows`; every body cell gets
/// inline CSS from `cells[row][column]` (colors, bold/italic, alignment).
/// A cell with `hidden = true` is rendered empty.
pub fn html_table_fragment(
    columns: &[String],
    rows: &[Vec<String>],
    cells: &[Vec<Appearance>],
) -> String {
    let mut out = String::new();
    out.push_str("<table>\n");
    if !columns.is_empty() {
        out.push_str("<thead>\n<tr>");
        for column in columns {
            out.push_str(&format!("<th>{}</th>", escape_html(column)));
        }
        out.push_str("</tr>\n</thead>\n");
    }
    out.push_str("<tbody>\n");
    for (row_index, row) in rows.iter().enumerate() {
        out.push_str("<tr>");
        for (cell_index, text) in row.iter().enumerate() {
            let appearance = cells.get(row_index).and_then(|r| r.get(cell_index));
            let hidden = appearance.and_then(|a| a.hidden) == Some(true);
            let style = appearance.map(appearance_css).unwrap_or_default();
            let body = if hidden {
                String::new()
            } else {
                escape_html(text)
            };
            if style.is_empty() {
                out.push_str(&format!("<td>{}</td>", body));
            } else {
                out.push_str(&format!(
                    "<td style=\"{}\">{}</td>",
                    escape_html(&style),
                    body
                ));
            }
        }
        out.push_str("</tr>\n");
    }
    out.push_str("</tbody>\n</table>\n");
    out
}

fn sanitize_sheet_name(name: &str) -> String {
    let replaced: String = name
        .trim()
        .chars()
        .map(|c| {
            if matches!(c, ':' | '\\' | '/' | '?' | '*' | '[' | ']') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = replaced.trim_matches('\'').trim();
    if trimmed.is_empty() {
        "Лист1".to_string()
    } else {
        trimmed.chars().take(31).collect()
    }
}

/// Escapes one CSV field (RFC 4180): fields containing the delimiter, a double
/// quote or a line break are wrapped in quotes, inner quotes are doubled.
pub fn escape_csv_field(field: &str, delimiter: char) -> String {
    if field.contains(delimiter)
        || field.contains('"')
        || field.contains('\n')
        || field.contains('\r')
    {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

/// A flat table of presented cell texts: report columns plus string rows.
///
/// Built from a [`CompositionResult`] ([`ReportTable::from_composition`]),
/// from named value rows ([`ReportTable::from_map_rows`]) or from rendered
/// print template rows ([`PrintTemplate::render_table`]), then exported to
/// CSV (with UTF-8 BOM and CRLF for Excel) or HTML.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReportTable {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

impl ReportTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_columns<I, S>(columns: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            columns: columns.into_iter().map(Into::into).collect(),
            rows: Vec::new(),
        }
    }

    /// Builds a table from a composition result using 1C presentation rules.
    pub fn from_composition(result: &CompositionResult) -> Self {
        Self::from_value_rows(&result.columns, &result.rows)
    }

    /// Builds a table from raw columns and value rows.
    pub fn from_value_rows(columns: &[String], rows: &[Vec<Value>]) -> Self {
        Self {
            columns: columns.to_vec(),
            rows: rows
                .iter()
                .map(|row| row.iter().map(presentation).collect())
                .collect(),
        }
    }

    /// Builds a table from named rows (for example rows rendered by a
    /// [`PrintTemplate`]); missing columns become empty cells.
    pub fn from_map_rows(columns: &[String], rows: &[BTreeMap<String, Value>]) -> Self {
        let rows = rows
            .iter()
            .map(|row| {
                columns
                    .iter()
                    .map(|column| {
                        row.get(column)
                            .map(presentation)
                            .unwrap_or_default()
                    })
                    .collect()
            })
            .collect();
        Self {
            columns: columns.to_vec(),
            rows,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    pub fn push_row<I, S>(&mut self, row: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.rows.push(row.into_iter().map(Into::into).collect());
    }

    /// Renders CSV with a comma delimiter, UTF-8 BOM and CRLF line endings.
    pub fn to_csv(&self) -> String {
        self.to_csv_with_delimiter(',')
    }

    /// Renders CSV with a custom delimiter (for example `;` for Russian
    /// Excel), UTF-8 BOM and CRLF line endings.
    pub fn to_csv_with_delimiter(&self, delimiter: char) -> String {
        let line = |cells: &[String]| -> String {
            cells
                .iter()
                .map(|cell| escape_csv_field(cell, delimiter))
                .collect::<Vec<_>>()
                .join(&delimiter.to_string())
        };
        let mut out = String::from(UTF8_BOM);
        let has_header = !self.columns.is_empty();
        if has_header {
            out.push_str(&line(&self.columns));
            out.push_str("\r\n");
        }
        for row in &self.rows {
            out.push_str(&line(row));
            out.push_str("\r\n");
        }
        out
    }

    /// Renders a standalone HTML5 document with the table.
    pub fn to_html(&self) -> String {
        self.to_html_with_title("")
    }

    /// Renders a standalone HTML5 document with a heading and document title.
    pub fn to_html_with_title(&self, title: &str) -> String {
        let mut out = String::new();
        out.push_str("<!DOCTYPE html>\n<html lang=\"ru\">\n<head>\n<meta charset=\"utf-8\">\n");
        out.push_str(&format!("<title>{}</title>\n", escape_html(title)));
        out.push_str(
            "<style>table{border-collapse:collapse}th,td{border:1px solid #999;padding:4px 8px;text-align:left;vertical-align:top;white-space:pre-wrap}th{background:#f0f0f0}</style>\n",
        );
        out.push_str("</head>\n<body>\n");
        if !title.is_empty() {
            out.push_str(&format!("<h1>{}</h1>\n", escape_html(title)));
        }
        out.push_str("<table>\n");
        if !self.columns.is_empty() {
            out.push_str("<thead>\n<tr>");
            for column in &self.columns {
                out.push_str(&format!("<th>{}</th>", escape_html(column)));
            }
            out.push_str("</tr>\n</thead>\n");
        }
        out.push_str("<tbody>\n");
        for row in &self.rows {
            out.push_str("<tr>");
            for cell in row {
                out.push_str(&format!("<td>{}</td>", escape_html(cell)));
            }
            out.push_str("</tr>\n");
        }
        out.push_str("</tbody>\n</table>\n</body>\n</html>\n");
        out
    }

    /// Renders the table as a SpreadsheetML 2003 XML workbook (`.xml`) that
    /// Excel/LibreOffice can open, with a header style for the column row.
    pub fn to_spreadsheet_xml(&self) -> String {
        self.to_spreadsheet_xml_with_sheet_name("Отчет")
    }

    /// Renders the table as SpreadsheetML 2003 XML using `sheet_name` as the
    /// worksheet name (invalid Excel sheet characters are replaced and the
    /// name is truncated to 31 characters).
    pub fn to_spreadsheet_xml_with_sheet_name(&self, sheet_name: &str) -> String {
        let sheet = sanitize_sheet_name(sheet_name);
        let col_count = self
            .columns
            .len()
            .max(self.rows.iter().map(Vec::len).max().unwrap_or(0));
        let mut widths = vec![0usize; col_count];
        for (i, column) in self.columns.iter().enumerate() {
            widths[i] = widths[i].max(column.chars().count());
        }
        for row in &self.rows {
            for (i, cell) in row.iter().enumerate() {
                if i < widths.len() {
                    widths[i] = widths[i].max(cell.chars().count());
                }
            }
        }
        let mut out = String::new();
        out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
        out.push_str("<?mso-application progid=\"Excel.Sheet\"?>\n");
        out.push_str("<Workbook xmlns=\"urn:schemas-microsoft-com:office:spreadsheet\"\n");
        out.push_str(" xmlns:o=\"urn:schemas-microsoft-com:office:office\"\n");
        out.push_str(" xmlns:x=\"urn:schemas-microsoft-com:office:excel\"\n");
        out.push_str(" xmlns:ss=\"urn:schemas-microsoft-com:office:spreadsheet\"\n");
        out.push_str(" xmlns:html=\"http://www.w3.org/TR/REC-html40\">\n");
        out.push_str(" <Styles>\n");
        out.push_str("  <Style ss:ID=\"Default\" ss:Name=\"Normal\"><Alignment ss:Vertical=\"Top\" ss:WrapText=\"1\"/><Font ss:FontName=\"Arial\" ss:Size=\"10\"/></Style>\n");
        out.push_str("  <Style ss:ID=\"Header\"><Alignment ss:Vertical=\"Center\" ss:WrapText=\"1\"/><Font ss:FontName=\"Arial\" ss:Size=\"10\" ss:Bold=\"1\"/><Interior ss:Color=\"#F0F0F0\" ss:Pattern=\"Solid\"/></Style>\n");
        out.push_str(" </Styles>\n");
        out.push_str(&format!(" <Worksheet ss:Name=\"{}\">\n", escape_xml(&sheet)));
        out.push_str("  <Table>\n");
        for width in &widths {
            let points = ((*width as f64) * 6.0 + 18.0).clamp(42.0, 360.0);
            out.push_str(&format!(
                "   <Column ss:AutoFitWidth=\"0\" ss:Width=\"{:.0}\"/>\n",
                points
            ));
        }
        if !self.columns.is_empty() {
            out.push_str("   <Row ss:StyleID=\"Header\">\n");
            for column in &self.columns {
                out.push_str(&format!(
                    "    <Cell><Data ss:Type=\"String\">{}</Data></Cell>\n",
                    escape_xml(column)
                ));
            }
            out.push_str("   </Row>\n");
        }
        for row in &self.rows {
            if row.is_empty() {
                out.push_str("   <Row/>\n");
                continue;
            }
            out.push_str("   <Row>\n");
            for cell in row {
                out.push_str(&format!(
                    "    <Cell><Data ss:Type=\"String\">{}</Data></Cell>\n",
                    escape_xml(cell)
                ));
            }
            out.push_str("   </Row>\n");
        }
        out.push_str("  </Table>\n");
        out.push_str(" </Worksheet>\n");
        out.push_str("</Workbook>\n");
        out
    }

    /// Writes the SpreadsheetML 2003 XML export to `path`.
    pub fn save_spreadsheet_xml(&self, path: impl AsRef<Path>) -> std::io::Result<()> {
        std::fs::write(path, self.to_spreadsheet_xml())
    }

    /// Writes the SpreadsheetML 2003 XML export with a custom sheet name.
    pub fn save_spreadsheet_xml_with_sheet_name(
        &self,
        path: impl AsRef<Path>,
        sheet_name: &str,
    ) -> std::io::Result<()> {
        std::fs::write(path, self.to_spreadsheet_xml_with_sheet_name(sheet_name))
    }

    /// Writes the CSV export (with UTF-8 BOM) to `path`.
    pub fn save_csv(&self, path: impl AsRef<Path>) -> std::io::Result<()> {
        std::fs::write(path, self.to_csv())
    }

    /// Writes the CSV export with a custom delimiter to `path`.
    pub fn save_csv_with_delimiter(
        &self,
        path: impl AsRef<Path>,
        delimiter: char,
    ) -> std::io::Result<()> {
        std::fs::write(path, self.to_csv_with_delimiter(delimiter))
    }

    /// Writes the HTML export to `path`.
    pub fn save_html(&self, path: impl AsRef<Path>) -> std::io::Result<()> {
        std::fs::write(path, self.to_html())
    }

    /// Writes the HTML export with the given document title to `path`.
    pub fn save_html_with_title(
        &self,
        path: impl AsRef<Path>,
        title: &str,
    ) -> std::io::Result<()> {
        std::fs::write(path, self.to_html_with_title(title))
    }
}

/// Distinct cell formatting of a [`StyledReportTable`] used to build
/// SpreadsheetML styles (one `<Style>` per distinct combination).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct DcsCellStyle {
    color: Option<String>,
    background: Option<String>,
    bold: bool,
    italic: bool,
    horizontal: Option<&'static str>,
    vertical: Option<&'static str>,
}

/// Extracts the SpreadsheetML-relevant formatting of an appearance (`None`
/// when the cell only carries text/format/hidden, which do not need a style).
fn dcs_cell_style(appearance: &Appearance) -> Option<DcsCellStyle> {
    let style = DcsCellStyle {
        color: appearance.color.as_deref().and_then(css_color),
        background: appearance.background.as_deref().and_then(css_color),
        bold: appearance.bold == Some(true),
        italic: appearance.italic == Some(true),
        horizontal: appearance
            .horizontal_align
            .as_deref()
            .and_then(css_horizontal),
        vertical: appearance.vertical_align.as_deref().and_then(css_vertical),
    };
    if style.color.is_none()
        && style.background.is_none()
        && !style.bold
        && !style.italic
        && style.horizontal.is_none()
        && style.vertical.is_none()
    {
        None
    } else {
        Some(style)
    }
}

fn spreadsheet_horizontal(align: &str) -> &'static str {
    match align {
        "left" => "Left",
        "center" => "Center",
        "right" => "Right",
        "justify" => "Justify",
        _ => "Left",
    }
}

fn spreadsheet_vertical(align: &str) -> &'static str {
    match align {
        "top" => "Top",
        "middle" => "Center",
        "bottom" => "Bottom",
        _ => "Top",
    }
}

/// A [`ReportTable`] together with the DCS appearance resolved for its cells
/// (`<appearance>` / `<conditionalAppearance>` of the composition settings).
///
/// [`StyledReportTable::from_composition`] resolves the per-cell appearance
/// (unconditional report appearance plus conditional rules), applies the
/// replacement text (`Текст`) and the modeled format subset (`Формат`) to the
/// cell texts and keeps the appearance grid for the styled exports:
/// - [`Self::to_html_with_title`] emits inline CSS for colors, bold/italic
///   and alignment, omits hidden rows/columns and blanks hidden cells;
/// - [`Self::to_spreadsheet_xml_with_sheet_name`] emits one SpreadsheetML
///   style per distinct cell appearance (font color, interior color,
///   alignment) and omits hidden rows/columns;
/// - [`Self::to_csv`] exports the visible rows/columns with styled texts.
///
/// Modeled: see [`crate::query::dcs::resolve_appearance`] and
/// [`format_presentation`] for the supported appearance/format subset.
#[derive(Debug, Clone, PartialEq)]
pub struct StyledReportTable {
    /// Cell texts (replacement text and format already applied) including
    /// hidden rows/columns; use [`Self::visible_table`] for the visible view.
    pub table: ReportTable,
    /// Appearance resolved for every cell of `table`.
    pub appearance: AppearanceGrid,
}

impl StyledReportTable {
    /// Builds a styled table from a composition result and the settings that
    /// were applied to it (unconditional + conditional appearance rules).
    pub fn from_composition(result: &CompositionResult, settings: &Settings) -> Self {
        let appearance = resolve_appearance(result, settings);
        let rows = result
            .rows
            .iter()
            .enumerate()
            .map(|(row_index, row)| {
                row.iter()
                    .enumerate()
                    .map(|(column_index, value)| match appearance.cell(row_index, column_index) {
                        Some(cell) => appearance_value_text(value, cell),
                        None => presentation(value),
                    })
                    .collect()
            })
            .collect();
        Self {
            table: ReportTable {
                columns: result.columns.clone(),
                rows,
            },
            appearance,
        }
    }

    /// Plain table of the visible rows and columns: hidden rows/columns are
    /// removed and hidden cells are blanked (cell texts already carry the
    /// replacement text and format).
    pub fn visible_table(&self) -> ReportTable {
        let visible_columns = self.appearance.visible_columns();
        let visible_rows = self.appearance.visible_rows();
        let columns = visible_columns
            .iter()
            .map(|&column| self.table.columns.get(column).cloned().unwrap_or_default())
            .collect();
        let rows = visible_rows
            .iter()
            .map(|&row_index| {
                let row = self.table.rows.get(row_index).cloned().unwrap_or_default();
                visible_columns
                    .iter()
                    .map(|&column| {
                        let hidden = self
                            .appearance
                            .cell(row_index, column)
                            .and_then(|cell| cell.hidden)
                            == Some(true);
                        if hidden {
                            String::new()
                        } else {
                            row.get(column).cloned().unwrap_or_default()
                        }
                    })
                    .collect()
            })
            .collect();
        ReportTable { columns, rows }
    }

    /// CSV export of the visible rows/columns (UTF-8 BOM, comma, CRLF).
    pub fn to_csv(&self) -> String {
        self.visible_table().to_csv()
    }

    /// HTML export of the visible rows/columns with inline cell styles.
    pub fn to_html(&self) -> String {
        self.to_html_with_title("")
    }

    /// HTML export with a document title/heading, honoring colors, bold,
    /// italic, alignment and hidden rows/columns.
    pub fn to_html_with_title(&self, title: &str) -> String {
        let visible_columns = self.appearance.visible_columns();
        let visible_rows = self.appearance.visible_rows();
        let columns: Vec<String> = visible_columns
            .iter()
            .map(|&column| self.table.columns.get(column).cloned().unwrap_or_default())
            .collect();
        let rows: Vec<Vec<String>> = visible_rows
            .iter()
            .map(|&row_index| {
                let row = self.table.rows.get(row_index).cloned().unwrap_or_default();
                visible_columns
                    .iter()
                    .map(|&column| row.get(column).cloned().unwrap_or_default())
                    .collect()
            })
            .collect();
        let cells: Vec<Vec<Appearance>> = visible_rows
            .iter()
            .map(|&row_index| {
                visible_columns
                    .iter()
                    .map(|&column| {
                        self.appearance
                            .cell(row_index, column)
                            .cloned()
                            .unwrap_or_default()
                    })
                    .collect()
            })
            .collect();
        let mut out = String::new();
        out.push_str("<!DOCTYPE html>\n<html lang=\"ru\">\n<head>\n<meta charset=\"utf-8\">\n");
        out.push_str(&format!("<title>{}</title>\n", escape_html(title)));
        out.push_str(
            "<style>table{border-collapse:collapse}th,td{border:1px solid #999;padding:4px 8px;text-align:left;vertical-align:top;white-space:pre-wrap}th{background:#f0f0f0}</style>\n",
        );
        out.push_str("</head>\n<body>\n");
        if !title.is_empty() {
            out.push_str(&format!("<h1>{}</h1>\n", escape_html(title)));
        }
        out.push_str(&html_table_fragment(&columns, &rows, &cells));
        out.push_str("</body>\n</html>\n");
        out
    }

    /// SpreadsheetML 2003 XML export (worksheet named `Отчет`).
    pub fn to_spreadsheet_xml(&self) -> String {
        self.to_spreadsheet_xml_with_sheet_name("Отчет")
    }

    /// SpreadsheetML 2003 XML export with a custom worksheet name, honoring
    /// colors (font/interior), bold/italic, alignment and hidden rows/columns.
    pub fn to_spreadsheet_xml_with_sheet_name(&self, sheet_name: &str) -> String {
        let sheet = sanitize_sheet_name(sheet_name);
        let visible_columns = self.appearance.visible_columns();
        let visible_rows = self.appearance.visible_rows();
        let mut styles: Vec<DcsCellStyle> = Vec::new();
        let mut style_ids: BTreeMap<DcsCellStyle, usize> = BTreeMap::new();
        for &row_index in &visible_rows {
            for &column in &visible_columns {
                if let Some(style) = self
                    .appearance
                    .cell(row_index, column)
                    .and_then(dcs_cell_style)
                {
                    if !style_ids.contains_key(&style) {
                        let id = styles.len() + 1;
                        styles.push(style.clone());
                        style_ids.insert(style, id);
                    }
                }
            }
        }
        let mut widths = vec![0usize; visible_columns.len()];
        for (position, &column) in visible_columns.iter().enumerate() {
            if let Some(name) = self.table.columns.get(column) {
                widths[position] = widths[position].max(name.chars().count());
            }
        }
        for &row_index in &visible_rows {
            if let Some(row) = self.table.rows.get(row_index) {
                for (position, &column) in visible_columns.iter().enumerate() {
                    if let Some(cell) = row.get(column) {
                        widths[position] = widths[position].max(cell.chars().count());
                    }
                }
            }
        }
        let mut out = String::new();
        out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
        out.push_str("<?mso-application progid=\"Excel.Sheet\"?>\n");
        out.push_str("<Workbook xmlns=\"urn:schemas-microsoft-com:office:spreadsheet\"\n");
        out.push_str(" xmlns:o=\"urn:schemas-microsoft-com:office:office\"\n");
        out.push_str(" xmlns:x=\"urn:schemas-microsoft-com:office:excel\"\n");
        out.push_str(" xmlns:ss=\"urn:schemas-microsoft-com:office:spreadsheet\"\n");
        out.push_str(" xmlns:html=\"http://www.w3.org/TR/REC-html40\">\n");
        out.push_str(" <Styles>\n");
        out.push_str("  <Style ss:ID=\"Default\" ss:Name=\"Normal\"><Alignment ss:Vertical=\"Top\" ss:WrapText=\"1\"/><Font ss:FontName=\"Arial\" ss:Size=\"10\"/></Style>\n");
        out.push_str("  <Style ss:ID=\"Header\"><Alignment ss:Vertical=\"Center\" ss:WrapText=\"1\"/><Font ss:FontName=\"Arial\" ss:Size=\"10\" ss:Bold=\"1\"/><Interior ss:Color=\"#F0F0F0\" ss:Pattern=\"Solid\"/></Style>\n");
        for (index, style) in styles.iter().enumerate() {
            out.push_str(&format!("  <Style ss:ID=\"Dcs{}\">\n", index + 1));
            let mut alignment = String::new();
            if let Some(horizontal) = style.horizontal {
                alignment.push_str(&format!(
                    " ss:Horizontal=\"{}\"",
                    spreadsheet_horizontal(horizontal)
                ));
            }
            if let Some(vertical) = style.vertical {
                alignment.push_str(&format!(
                    " ss:Vertical=\"{}\"",
                    spreadsheet_vertical(vertical)
                ));
            }
            if !alignment.is_empty() {
                out.push_str(&format!(
                    "   <Alignment{} ss:WrapText=\"1\"/>\n",
                    alignment
                ));
            }
            let mut font = String::new();
            if let Some(color) = &style.color {
                font.push_str(&format!(" ss:Color=\"{}\"", escape_xml(color)));
            }
            if style.bold {
                font.push_str(" ss:Bold=\"1\"");
            }
            if style.italic {
                font.push_str(" ss:Italic=\"1\"");
            }
            out.push_str(&format!(
                "   <Font ss:FontName=\"Arial\" ss:Size=\"10\"{}/>\n",
                font
            ));
            if let Some(background) = &style.background {
                out.push_str(&format!(
                    "   <Interior ss:Color=\"{}\" ss:Pattern=\"Solid\"/>\n",
                    escape_xml(background)
                ));
            }
            out.push_str("  </Style>\n");
        }
        out.push_str(" </Styles>\n");
        out.push_str(&format!(" <Worksheet ss:Name=\"{}\">\n", escape_xml(&sheet)));
        out.push_str("  <Table>\n");
        for width in &widths {
            let points = ((*width as f64) * 6.0 + 18.0).clamp(42.0, 360.0);
            out.push_str(&format!(
                "   <Column ss:AutoFitWidth=\"0\" ss:Width=\"{:.0}\"/>\n",
                points
            ));
        }
        if !self.table.columns.is_empty() && !visible_columns.is_empty() {
            out.push_str("   <Row ss:StyleID=\"Header\">\n");
            for &column in &visible_columns {
                let name = self.table.columns.get(column).cloned().unwrap_or_default();
                out.push_str(&format!(
                    "    <Cell><Data ss:Type=\"String\">{}</Data></Cell>\n",
                    escape_xml(&name)
                ));
            }
            out.push_str("   </Row>\n");
        }
        for &row_index in &visible_rows {
            if visible_columns.is_empty() {
                out.push_str("   <Row/>\n");
                continue;
            }
            let row = self.table.rows.get(row_index).cloned().unwrap_or_default();
            out.push_str("   <Row>\n");
            for &column in &visible_columns {
                let appearance = self.appearance.cell(row_index, column);
                let hidden =
                    appearance.and_then(|cell| cell.hidden) == Some(true);
                let text = if hidden {
                    String::new()
                } else {
                    row.get(column).cloned().unwrap_or_default()
                };
                let style_id = appearance
                    .and_then(dcs_cell_style)
                    .and_then(|style| style_ids.get(&style).copied());
                match style_id {
                    Some(id) => out.push_str(&format!(
                        "    <Cell ss:StyleID=\"Dcs{}\"><Data ss:Type=\"String\">{}</Data></Cell>\n",
                        id,
                        escape_xml(&text)
                    )),
                    None => out.push_str(&format!(
                        "    <Cell><Data ss:Type=\"String\">{}</Data></Cell>\n",
                        escape_xml(&text)
                    )),
                }
            }
            out.push_str("   </Row>\n");
        }
        out.push_str("  </Table>\n </Worksheet>\n</Workbook>\n");
        out
    }
}

/// Convenience: exports a composition result to CSV (UTF-8 BOM, comma, CRLF).
pub fn export_result_csv(result: &CompositionResult) -> String {
    ReportTable::from_composition(result).to_csv()
}

/// Convenience: exports a composition result to an HTML document.
pub fn export_result_html(result: &CompositionResult, title: &str) -> String {
    ReportTable::from_composition(result).to_html_with_title(title)
}

/// Print form failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrintError {
    UnknownArea(String),
    UnknownParameter { area: String, name: String },
    /// `offset` is the character offset of `{{` inside the area text.
    UnterminatedPlaceholder { area: String, offset: usize },
}
impl fmt::Display for PrintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PrintError::UnknownArea(area) => write!(f, "unknown print area '{}'", area),
            PrintError::UnknownParameter { area, name } => {
                write!(f, "area '{}': unknown parameter '{}'", area, name)
            }
            PrintError::UnterminatedPlaceholder { area, offset } => write!(
                f,
                "area '{}': unterminated placeholder at offset {}",
                area, offset
            ),
        }
    }
}

impl std::error::Error for PrintError {}

/// A report: composition schema plus its print template.
#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub name: String,
    pub schema: CompositionSchema,
    pub template: PrintTemplate,
    /// Area rendered for every composition row (defaults to the first area).
    pub row_area: String,
}

impl Report {
    pub fn new(name: impl Into<String>, schema: CompositionSchema) -> Self {
        Self {
            name: name.into(),
            schema,
            template: PrintTemplate::new(),
            row_area: String::new(),
        }
    }

    /// Builds a report with default composition settings from a single query
    /// (for example a query over raw `.dt` tables such as `Reference53`).
    pub fn from_query(name: impl Into<String>, query: impl Into<String>) -> Self {
        let name = name.into();
        let schema = CompositionSchema::new(name.clone(), query);
        Report::new(name, schema)
    }

    pub fn with_template(mut self, template: PrintTemplate) -> Self {
        self.template = template;
        self
    }

    pub fn with_row_area(mut self, area: impl Into<String>) -> Self {
        self.row_area = area.into();
        self
    }

    pub fn execute(
        &self,
        db: &Db,
        params: &BTreeMap<String, Value>,
    ) -> Result<CompositionResult, QueryError> {
        self.schema.execute(db, params)
    }

    /// Converts a composition result into named rows (column name -> value).
    pub fn result_rows(&self, result: &CompositionResult) -> Vec<BTreeMap<String, Value>> {
        result
            .rows
            .iter()
            .map(|row| {
                result
                    .columns
                    .iter()
                    .cloned()
                    .zip(row.iter().cloned())
                    .collect()
            })
            .collect()
    }

    /// Executes the schema and renders `row_area` for every result row.
    pub fn print(
        &self,
        db: &Db,
        params: &BTreeMap<String, Value>,
    ) -> Result<Vec<String>, ReportError> {
        let result = self.execute(db, params)?;
        let area = if self.row_area.is_empty() {
            self.template
                .area_names()
                .first()
                .copied()
                .unwrap_or_default()
        } else {
            self.row_area.as_str()
        };
        let rows = self.result_rows(&result);
        Ok(self.template.render_rows(area, &rows)?)
    }

    /// Executes the schema and returns the result as an exportable table.
    pub fn table(
        &self,
        db: &Db,
        params: &BTreeMap<String, Value>,
    ) -> Result<ReportTable, ReportError> {
        let result = self.execute(db, params)?;
        Ok(ReportTable::from_composition(&result))
    }

    /// Executes the schema and returns the result as a [`StyledReportTable`]
    /// carrying the resolved composition appearance (unconditional report
    /// appearance + conditional rules) for styled exports.
    pub fn styled_table(
        &self,
        db: &Db,
        params: &BTreeMap<String, Value>,
    ) -> Result<StyledReportTable, ReportError> {
        let result = self.execute(db, params)?;
        Ok(StyledReportTable::from_composition(
            &result,
            &self.schema.settings,
        ))
    }

    /// Executes the schema and exports the result to an HTML document that
    /// honors the composition appearance (colors, bold/italic, alignment,
    /// replacement text, format, hidden rows/columns).
    pub fn export_html_styled(
        &self,
        db: &Db,
        params: &BTreeMap<String, Value>,
    ) -> Result<String, ReportError> {
        Ok(self
            .styled_table(db, params)?
            .to_html_with_title(&self.name))
    }

    /// Executes the schema and exports the result to SpreadsheetML 2003 XML
    /// honoring the composition appearance.
    pub fn export_spreadsheet_xml_styled(
        &self,
        db: &Db,
        params: &BTreeMap<String, Value>,
    ) -> Result<String, ReportError> {
        Ok(self
            .styled_table(db, params)?
            .to_spreadsheet_xml_with_sheet_name(&self.name))
    }

    /// Executes the schema and exports the result to CSV (UTF-8 BOM, comma).
    pub fn export_csv(
        &self,
        db: &Db,
        params: &BTreeMap<String, Value>,
    ) -> Result<String, ReportError> {
        Ok(self.table(db, params)?.to_csv())
    }

    /// Executes the schema and exports the result to CSV with a custom
    /// delimiter (for example `;`).
    pub fn export_csv_with_delimiter(
        &self,
        db: &Db,
        params: &BTreeMap<String, Value>,
        delimiter: char,
    ) -> Result<String, ReportError> {
        Ok(self.table(db, params)?.to_csv_with_delimiter(delimiter))
    }

    /// Executes the schema and exports the result to an HTML document titled
    /// with the report name.
    pub fn export_html(
        &self,
        db: &Db,
        params: &BTreeMap<String, Value>,
    ) -> Result<String, ReportError> {
        Ok(self
            .table(db, params)?
            .to_html_with_title(&self.name))
    }

    /// Executes the schema and exports the result as a SpreadsheetML 2003 XML
    /// workbook (worksheet named after the report).
    pub fn export_spreadsheet_xml(
        &self,
        db: &Db,
        params: &BTreeMap<String, Value>,
    ) -> Result<String, ReportError> {
        Ok(self
            .table(db, params)?
            .to_spreadsheet_xml_with_sheet_name(&self.name))
    }

    /// Executes the schema and writes the CSV export (UTF-8 BOM) to `path`.
    pub fn save_csv(
        &self,
        db: &Db,
        params: &BTreeMap<String, Value>,
        path: impl AsRef<Path>,
    ) -> Result<(), ReportError> {
        let content = self.export_csv(db, params)?;
        std::fs::write(path, content).map_err(|e| ReportError::Io(e.to_string()))
    }

    /// Executes the schema and writes the SpreadsheetML 2003 XML export to
    /// `path`.
    pub fn save_spreadsheet_xml(
        &self,
        db: &Db,
        params: &BTreeMap<String, Value>,
        path: impl AsRef<Path>,
    ) -> Result<(), ReportError> {
        let content = self.export_spreadsheet_xml(db, params)?;
        std::fs::write(path, content).map_err(|e| ReportError::Io(e.to_string()))
    }

    /// Executes the schema and writes the HTML export to `path`.
    pub fn save_html(
        &self,
        db: &Db,
        params: &BTreeMap<String, Value>,
        path: impl AsRef<Path>,
    ) -> Result<(), ReportError> {
        let content = self.export_html(db, params)?;
        std::fs::write(path, content).map_err(|e| ReportError::Io(e.to_string()))
    }
}

/// Report execution or printing failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReportError {
    Query(QueryError),
    Print(PrintError),
    /// File write failure during export (`path`/message).
    Io(String),
}

impl From<QueryError> for ReportError {
    fn from(error: QueryError) -> Self {
        ReportError::Query(error)
    }
}

impl From<PrintError> for ReportError {
    fn from(error: PrintError) -> Self {
        ReportError::Print(error)
    }
}

impl fmt::Display for ReportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReportError::Query(e) => write!(f, "{}", e),
            ReportError::Print(e) => write!(f, "{}", e),
            ReportError::Io(e) => write!(f, "export failed: {}", e),
        }
    }
}

impl std::error::Error for ReportError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::demo::demo_configuration;

    fn params(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }

    #[test]
    fn renders_placeholders_with_1c_presentation() {
        let template = PrintTemplate::new().with_area(
            "Заголовок",
            "Отчёт {{Имя}} от {{Дата}}: {{Сумма}} ({{Флаг}}){{Пусто}}",
        );
        let params = params(&[
            ("Имя", Value::String("Продажи".into())),
            ("Дата", Value::Date("01.02.2026".into())),
            ("Сумма", Value::Number(1234.5)),
            ("Флаг", Value::Bool(true)),
            ("Пусто", Value::Undefined),
        ]);
        assert_eq!(
            template.render("Заголовок", &params).unwrap(),
            "Отчёт Продажи от 01.02.2026: 1234.5 (Да)"
        );
    }

    #[test]
    fn presentation_formats_values() {
        assert_eq!(presentation(&Value::Number(10.0)), "10");
        assert_eq!(presentation(&Value::Number(10.25)), "10.25");
        assert_eq!(presentation(&Value::Bool(false)), "Нет");
        assert_eq!(presentation(&Value::Null), "");
        assert_eq!(
            presentation(&Value::Ref(crate::core::Ref::new("Номенклатура", "0001"))),
            "Номенклатура.0001"
        );
    }

    #[test]
    fn render_errors_are_reported() {
        let template = PrintTemplate::new().with_area("A", "{{Нет}}");
        assert_eq!(
            template.render("A", &BTreeMap::new()),
            Err(PrintError::UnknownParameter {
                area: "A".into(),
                name: "Нет".into()
            })
        );
        assert_eq!(
            template.render("B", &BTreeMap::new()),
            Err(PrintError::UnknownArea("B".into()))
        );

        let broken = PrintTemplate::new().with_area("A", "начало {{Имя");
        assert_eq!(
            broken.render("A", &params(&[("Имя", Value::String("x".into()))])),
            Err(PrintError::UnterminatedPlaceholder {
                area: "A".into(),
                offset: 7
            })
        );
    }

    #[test]
    fn renders_rows() {
        let template = PrintTemplate::new().with_area("Строка", "{{Товар}}: {{Цена}}");
        let rows = vec![
            params(&[
                ("Товар", Value::String("А".into())),
                ("Цена", Value::Number(10.0)),
            ]),
            params(&[
                ("Товар", Value::String("Б".into())),
                ("Цена", Value::Number(20.5)),
            ]),
        ];
        assert_eq!(
            template.render_rows("Строка", &rows).unwrap(),
            vec!["А: 10".to_string(), "Б: 20.5".to_string()]
        );
    }

    #[test]
    fn report_executes_and_prints_rows() {
        let mut db = Db::new(demo_configuration());
        let item = db
            .create_catalog_item("Номенклатура", "", "Демо-товар")
            .unwrap();
        db.catalog_item_mut("Номенклатура", &item.key)
            .unwrap()
            .attrs
            .insert("Цена".into(), Value::Number(100.0));

        let mut schema = CompositionSchema::new(
            "Товары",
            "ВЫБРАТЬ Наименование, Цена ИЗ Номенклатура",
        );
        schema.settings.order = vec![crate::query::dcs::OrderItem::asc("Наименование")];
        let template =
            PrintTemplate::new().with_area("Строка", "{{Наименование}} - {{Цена}} руб.");
        let report = Report::new("Список товаров", schema)
            .with_template(template)
            .with_row_area("Строка");

        let result = report.execute(&db, &BTreeMap::new()).unwrap();
        assert_eq!(result.rows.len(), 1);
        assert_eq!(
            report.print(&db, &BTreeMap::new()).unwrap(),
            vec!["Демо-товар - 100 руб.".to_string()]
        );
    }

    fn sample_result() -> CompositionResult {
        CompositionResult {
            columns: vec![
                "Наименование".into(),
                "Комментарий".into(),
                "Цена".into(),
            ],
            rows: vec![
                vec![
                    Value::String("Товар \"А\", смена\nстроки".into()),
                    Value::String(";точка с запятой".into()),
                    Value::Number(1234.5),
                ],
                vec![
                    Value::String("Обычный".into()),
                    Value::String("строка".into()),
                    Value::Number(10.0),
                ],
            ],
        }
    }

    #[test]
    fn escapes_html_special_characters() {
        assert_eq!(
            escape_html("<a href=\"x\" title='y'>&</a>"),
            "&lt;a href=&quot;x&quot; title=&#39;y&#39;&gt;&amp;&lt;/a&gt;"
        );
        assert_eq!(escape_html("Обычный текст"), "Обычный текст");
    }

    #[test]
    fn escapes_csv_fields_with_quotes_delimiters_and_newlines() {
        assert_eq!(escape_csv_field("просто", ','), "просто");
        assert_eq!(escape_csv_field("", ','), "");
        assert_eq!(escape_csv_field("с,запятой", ','), "\"с,запятой\"");
        assert_eq!(escape_csv_field("с;точкой", ','), "с;точкой");
        assert_eq!(escape_csv_field("с;точкой", ';'), "\"с;точкой\"");
        assert_eq!(
            escape_csv_field("кавычка \"x\"", ','),
            "\"кавычка \"\"x\"\"\""
        );
        assert_eq!(
            escape_csv_field("перенос\nстроки", ','),
            "\"перенос\nстроки\""
        );
        assert_eq!(
            escape_csv_field("перенос\r\nстроки", ','),
            "\"перенос\r\nстроки\""
        );
    }

    #[test]
    fn exports_composition_result_to_csv_with_bom_and_escaping() {
        let result = sample_result();
        let csv = export_result_csv(&result);
        assert!(csv.starts_with(UTF8_BOM));
        assert_eq!(&csv.as_bytes()[..3], &[0xEF, 0xBB, 0xBF]);
        assert_eq!(
            csv,
            format!(
                "{}Наименование,Комментарий,Цена\r\n\
                 \"Товар \"\"А\"\", смена\nстроки\",;точка с запятой,1234.5\r\n\
                 Обычный,строка,10\r\n",
                UTF8_BOM
            )
        );

        let table = ReportTable::from_composition(&result);
        assert_eq!(table.columns, vec!["Наименование", "Комментарий", "Цена"]);
        assert_eq!(table.row_count(), 2);
        assert!(!table.is_empty());

        let semicolon = table.to_csv_with_delimiter(';');
        assert!(semicolon.starts_with(UTF8_BOM));
        assert!(semicolon.contains("Наименование;Комментарий;Цена\r\n"));
        assert!(semicolon.contains("\"Товар \"\"А\"\", смена\nстроки\";\";точка с запятой\";1234.5\r\n"));
    }

    #[test]
    fn exports_empty_result_as_header_only() {
        let result = CompositionResult {
            columns: vec!["Товар".into(), "Сумма".into()],
            rows: Vec::new(),
        };
        let table = ReportTable::from_composition(&result);
        assert!(table.is_empty());
        assert_eq!(
            table.to_csv(),
            format!("{}Товар,Сумма\r\n", UTF8_BOM)
        );

        let html = export_result_html(&result, "Пустой отчёт");
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("<meta charset=\"utf-8\">"));
        assert!(html.contains("<title>Пустой отчёт</title>"));
        assert!(html.contains("<h1>Пустой отчёт</h1>"));
        assert!(html.contains("<th>Товар</th><th>Сумма</th>"));
        assert!(html.contains("<tbody>\n</tbody>"));
        assert!(!html.contains("<td>"));

        let no_columns = ReportTable::new();
        assert_eq!(no_columns.to_csv(), UTF8_BOM);
        let html = no_columns.to_html();
        assert!(html.contains("<tbody>\n</tbody>"));
        assert!(!html.contains("<thead>"));
        assert!(!html.contains("<h1>"));
    }

    #[test]
    fn exports_html_escapes_cells_and_title() {
        let result = CompositionResult {
            columns: vec!["<Товар>".into(), "Комментарий & \"Ко\"".into()],
            rows: vec![vec![
                Value::String("<b>Товар & \"Ко\"</b>".into()),
                Value::String("строка 1\nстрока 2".into()),
            ]],
        };
        let html = export_result_html(&result, "Отчёт <1> & '2'");
        assert!(html.contains("<title>Отчёт &lt;1&gt; &amp; &#39;2&#39;</title>"));
        assert!(html.contains("<h1>Отчёт &lt;1&gt; &amp; &#39;2&#39;</h1>"));
        assert!(html.contains("<th>&lt;Товар&gt;</th><th>Комментарий &amp; &quot;Ко&quot;</th>"));
        assert!(html.contains("<td>&lt;b&gt;Товар &amp; &quot;Ко&quot;&lt;/b&gt;</td>"));
        assert!(html.contains("<td>строка 1\nстрока 2</td>"));
        assert!(!html.contains("<b>Товар"));
    }

    #[test]
    fn template_renders_table_and_map_rows_convert() {
        let template = PrintTemplate::new().with_area("Строка", "{{Товар}}: {{Цена}}");
        let rows = vec![
            params(&[
                ("Товар", Value::String("А".into())),
                ("Цена", Value::Number(10.0)),
            ]),
            params(&[
                ("Товар", Value::String("Б".into())),
                ("Цена", Value::Number(20.5)),
            ]),
        ];
        let table = template.render_table("Строка", &rows).unwrap();
        assert_eq!(table.columns, vec!["Строка"]);
        assert_eq!(
            table.rows,
            vec![
                vec!["А: 10".to_string()],
                vec!["Б: 20.5".to_string()]
            ]
        );
        assert_eq!(
            table.to_csv(),
            format!("{}Строка\r\nА: 10\r\nБ: 20.5\r\n", UTF8_BOM)
        );

        let mapped = ReportTable::from_map_rows(
            &["Товар".to_string(), "Цена".to_string(), "Нет".to_string()],
            &rows,
        );
        assert_eq!(
            mapped.rows,
            vec![
                vec!["А".to_string(), "10".to_string(), String::new()],
                vec!["Б".to_string(), "20.5".to_string(), String::new()]
            ]
        );
    }

    #[test]
    fn report_exports_and_saves_csv_and_html() {
        let mut db = Db::new(demo_configuration());
        let item = db
            .create_catalog_item("Номенклатура", "", "Демо-товар")
            .unwrap();
        db.catalog_item_mut("Номенклатура", &item.key)
            .unwrap()
            .attrs
            .insert("Цена".into(), Value::Number(100.0));

        let mut schema = CompositionSchema::new(
            "Товары",
            "ВЫБРАТЬ Наименование, Цена ИЗ Номенклатура",
        );
        schema.settings.order = vec![crate::query::dcs::OrderItem::asc("Наименование")];
        let report = Report::new("Список товаров", schema);

        let csv = report.export_csv(&db, &BTreeMap::new()).unwrap();
        assert!(csv.starts_with(UTF8_BOM));
        assert!(csv.contains("Наименование,Цена\r\nДемо-товар,100\r\n"));

        let html = report.export_html(&db, &BTreeMap::new()).unwrap();
        assert!(html.contains("<title>Список товаров</title>"));
        assert!(html.contains("<h1>Список товаров</h1>"));
        assert!(html.contains("<th>Наименование</th><th>Цена</th>"));
        assert!(html.contains("<td>Демо-товар</td><td>100</td>"));

        let dir = std::env::temp_dir();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = dir.join(format!(
            "remove1c_report_export_{}_{}",
            std::process::id(),
            stamp
        ));
        let csv_path = base.with_extension("csv");
        let html_path = base.with_extension("html");

        report
            .save_csv(&db, &BTreeMap::new(), &csv_path)
            .unwrap();
        report
            .save_html(&db, &BTreeMap::new(), &html_path)
            .unwrap();
        let bytes = std::fs::read(&csv_path).unwrap();
        assert_eq!(&bytes[..3], &[0xEF, 0xBB, 0xBF]);
        assert_eq!(String::from_utf8(bytes).unwrap(), csv);
        let saved_html = std::fs::read_to_string(&html_path).unwrap();
        assert_eq!(saved_html, html);
        let _ = std::fs::remove_file(&csv_path);
        let _ = std::fs::remove_file(&html_path);

        let table = ReportTable::with_columns(["Колонка"]);
        assert_eq!(table.columns, vec!["Колонка"]);
        let mut table = table;
        table.push_row(["значение"]);
        assert_eq!(table.rows, vec![vec!["значение".to_string()]]);
    }

    #[test]
    fn report_export_propagates_query_errors() {
        let mut db = Db::new(demo_configuration());
        let schema = CompositionSchema::new("Ошибка", "ВЫБРАТЬ НетТакого Поля ИЗ Номенклатура");
        let report = Report::new("Ошибка", schema);
        let err = report
            .export_csv(&db, &BTreeMap::new())
            .unwrap_err();
        assert!(matches!(err, ReportError::Query(_)));
        // Sanity: a valid query still exports after the error path.
        let _ = db.create_catalog_item("Номенклатура", "", "Товар");
        assert!(matches!(
            report.export_html(&db, &BTreeMap::new()),
            Err(ReportError::Query(_))
        ));
    }

    #[test]
    fn report_over_raw_tables_prints_groups_totals_and_exports() {
        use crate::core::raw_store::{RawRef, RawTable, RawTableStore, RawValue};
        use crate::query::dcs::{Aggregate, AggregateOp};

        let mut db = Db::new(demo_configuration());
        let mut store = RawTableStore::new();
        let row = |id: [u8; 16], description: &str, kind: &str, amount: f64, date: &str| {
            vec![
                RawValue::Ref(Box::new(RawRef {
                    table: "Reference53".into(),
                    id: id.to_vec(),
                })),
                RawValue::String(description.into()),
                RawValue::String(kind.into()),
                RawValue::Number(amount),
                RawValue::Date(date.into()),
            ]
        };
        store.insert(RawTable {
            name: "Reference53".into(),
            schema_name: "Reference53".into(),
            kind: "N".into(),
            owner: String::new(),
            fields: vec![
                "ID".into(),
                "Description".into(),
                "Kind".into(),
                "Amount".into(),
                "Date".into(),
            ],
            field_types: vec![
                vec!["R->Reference53".into()],
                vec!["S".into()],
                vec!["S".into()],
                vec!["N".into()],
                vec!["T".into()],
            ],
            rows: vec![
                row([0x01; 16], "Товар <A>", "Товар", 10.5, "01.02.2026 10:00:00"),
                row([0x02; 16], "Товар <B>", "Товар", 20.0, "02.02.2026 00:00:00"),
                row([0x03; 16], "Услуга", "Услуга", 5.0, "03.02.2026 12:30:00"),
            ],
            prefixes: Vec::new(),
        });
        db.set_raw_tables(store);

        // Detail report with print template and typed presentations.
        let detail = Report::from_query(
            "Детали",
            "ВЫБРАТЬ Description, Amount, Date, ID ИЗ Reference53 УПОРЯДОЧИТЬ ПО Number",
        )
        .with_template(
            PrintTemplate::new()
                .with_area("Строка", "{{Description}}|{{Amount}}|{{Date}}|{{ID}}"),
        );
        // `Number` is not a raw field -> the query must fail cleanly.
        assert!(matches!(
            detail.print(&db, &BTreeMap::new()),
            Err(ReportError::Query(_))
        ));

        let detail = Report::from_query(
            "Детали",
            "ВЫБРАТЬ Description, Amount, Date, ID ИЗ Reference53 УПОРЯДОЧИТЬ ПО Amount",
        )
        .with_template(
            PrintTemplate::new()
                .with_area("Строка", "{{Description}}|{{Amount}}|{{Date}}|{{ID}}"),
        );
        let lines = detail.print(&db, &BTreeMap::new()).unwrap();
        assert_eq!(
            lines,
            vec![
                "Услуга|5|03.02.2026 12:30:00|Reference53.03030303030303030303030303030303",
                "Товар <A>|10.5|01.02.2026 10:00:00|Reference53.01010101010101010101010101010101",
                "Товар <B>|20|02.02.2026 00:00:00|Reference53.02020202020202020202020202020202",
            ]
        );
        let csv = detail.export_csv(&db, &BTreeMap::new()).unwrap();
        assert!(csv.starts_with(UTF8_BOM));
        assert!(csv.contains("Description,Amount,Date,ID\r\n"));
        assert!(csv.contains("Товар <A>,10.5,01.02.2026 10:00:00,Reference53.01010101010101010101010101010101\r\n"));
        let html = detail.export_html(&db, &BTreeMap::new()).unwrap();
        assert!(html.contains("<title>Детали</title>"));
        assert!(html.contains("<td>Товар &lt;A&gt;</td>"));
        assert!(html.contains("<td>01.02.2026 10:00:00</td>"));
        assert!(html.contains("<td>Reference53.03030303030303030303030303030303</td>"));

        // Grouped report with aggregates and a grand-total row over the raw table.
        let mut schema = CompositionSchema::new(
            "Итоги по видам",
            "ВЫБРАТЬ Kind, Amount ИЗ Reference53",
        );
        schema.settings.grouping = vec!["Kind".into()];
        schema.settings.aggregates = vec![
            Aggregate::new("Amount", AggregateOp::Sum, "Сумма"),
            Aggregate::new("Amount", AggregateOp::Count, "Кол"),
        ];
        schema.settings.include_totals = true;
        let grouped = Report::new("Итоги по видам", schema);
        let csv = grouped.export_csv(&db, &BTreeMap::new()).unwrap();
        assert_eq!(
            csv,
            format!(
                "{}Kind,Сумма,Кол\r\nТовар,30.5,2\r\nУслуга,5,1\r\n,35.5,3\r\n",
                UTF8_BOM
            )
        );
        let html = grouped.export_html(&db, &BTreeMap::new()).unwrap();
        assert!(html.contains("<td>30.5</td><td>2</td>"));
        assert!(html.contains("<td></td><td>35.5</td><td>3</td>"));
        assert!(html.contains("<h1>Итоги по видам</h1>"));

        // save_csv / save_html write the same content to disk.
        let dir = std::env::temp_dir().join(format!(
            "remove1c-report-raw-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let csv_path = dir.join("report.csv");
        let html_path = dir.join("report.html");
        grouped
            .save_csv(&db, &BTreeMap::new(), &csv_path)
            .unwrap();
        grouped
            .save_html(&db, &BTreeMap::new(), &html_path)
            .unwrap();
        let saved_csv = std::fs::read(&csv_path).unwrap();
        assert_eq!(&saved_csv[..3], &[0xEF, 0xBB, 0xBF]);
        assert_eq!(String::from_utf8(saved_csv).unwrap(), csv);
        assert_eq!(std::fs::read_to_string(&html_path).unwrap(), html);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn report_package_query_calculated_fields_case_and_filters() {
        use crate::query::dcs::{CalculatedField, Comparison, FilterItem, OrderItem};

        let mut db = Db::new(demo_configuration());
        let first = db
            .create_catalog_item("Номенклатура", "", "Демо-товар")
            .unwrap();
        db.catalog_item_mut("Номенклатура", &first.key)
            .unwrap()
            .attrs
            .insert("Цена".into(), Value::Number(100.0));
        let second = db
            .create_catalog_item("Номенклатура", "", "Второй")
            .unwrap();
        db.catalog_item_mut("Номенклатура", &second.key)
            .unwrap()
            .attrs
            .insert("Цена".into(), Value::Number(250.0));

        let mut schema = CompositionSchema::new(
            "Товары со скидкой",
            "ВЫБРАТЬ Наименование, Цена ПОМЕСТИТЬ ВТ_Цены ИЗ Номенклатура;
             ВЫБРАТЬ Наименование, Цена,
                 ВЫБОР КОГДА Цена >= 200 ТОГДА \"Дорогой\" ИНАЧЕ \"Обычный\" КОНЕЦ КАК Категория
             ИЗ ВТ_Цены КАК Т
             УПОРЯДОЧИТЬ ПО Цена",
        );
        schema.settings.calculated_fields = vec![
            CalculatedField::new("Скидка", "ЕСТЬNULL(Цена, 0) * 0.1"),
            CalculatedField::new("Подпись", "Категория + \": \" + Наименование"),
        ];
        schema.settings.fields = vec!["Подпись".into(), "Категория".into(), "Скидка".into()];
        schema.settings.filter = vec![FilterItem::new(
            "Скидка",
            Comparison::Ge,
            Value::Number(10.0),
        )];
        schema.settings.order = vec![OrderItem::desc("Скидка")];
        let report = Report::new("Товары", schema);

        let result = report.execute(&db, &BTreeMap::new()).unwrap();
        assert_eq!(result.columns, vec!["Подпись", "Категория", "Скидка"]);
        assert_eq!(
            result.rows,
            vec![
                vec![
                    Value::String("Дорогой: Второй".into()),
                    Value::String("Дорогой".into()),
                    Value::Number(25.0),
                ],
                vec![
                    Value::String("Обычный: Демо-товар".into()),
                    Value::String("Обычный".into()),
                    Value::Number(10.0),
                ],
            ]
        );
        let csv = report.export_csv(&db, &BTreeMap::new()).unwrap();
        assert!(csv.contains("Подпись,Категория,Скидка\r\n"));
        assert!(csv.contains("Дорогой: Второй,Дорогой,25\r\n"));
        let html = report.export_html(&db, &BTreeMap::new()).unwrap();
        assert!(html.contains("<td>Обычный: Демо-товар</td>"));
    }

    #[test]
    fn escapes_xml_and_exports_spreadsheetml_2003() {
        assert_eq!(
            escape_xml("<a href=\"x\" title='y'>&</a>"),
            "&lt;a href=&quot;x&quot; title=&apos;y&apos;&gt;&amp;&lt;/a&gt;"
        );
        assert_eq!(escape_xml("a\u{0001}b\nc"), "ab\nc");

        let result = sample_result();
        let table = ReportTable::from_composition(&result);
        let xml = table.to_spreadsheet_xml_with_sheet_name("Лист:1/тест*[]'");
        assert!(xml.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));
        assert!(xml.contains("<?mso-application progid=\"Excel.Sheet\"?>"));
        assert!(xml.contains("xmlns:ss=\"urn:schemas-microsoft-com:office:spreadsheet\""));
        assert!(xml.contains("<Worksheet ss:Name=\"Лист_1_тест___\">"));
        assert!(xml.contains("<Style ss:ID=\"Header\">"));
        assert!(xml.contains("<Row ss:StyleID=\"Header\">"));
        assert!(xml.contains("<Data ss:Type=\"String\">Наименование</Data>"));
        assert!(xml.contains("<Data ss:Type=\"String\">Товар &quot;А&quot;, смена\nстроки</Data>"));
        assert!(xml.contains("<Column ss:AutoFitWidth=\"0\" ss:Width="));
        assert!(xml.ends_with("</Workbook>\n"));

        let long_name = "0123456789012345678901234567890123456789";
        let long_xml = table.to_spreadsheet_xml_with_sheet_name(long_name);
        assert!(long_xml.contains("<Worksheet ss:Name=\"0123456789012345678901234567890\">"));

        let empty = ReportTable::new().to_spreadsheet_xml();
        assert!(empty.contains("<Worksheet ss:Name=\"Отчет\">"));
        assert!(!empty.contains("<Row"));
        assert!(empty.contains("<Table>\n  </Table>"));
        assert!(empty.contains("</Workbook>"));
    }

    #[test]
    fn report_exports_and_saves_spreadsheet_xml() {
        let mut db = Db::new(demo_configuration());
        let item = db
            .create_catalog_item("Номенклатура", "", "Демо-товар")
            .unwrap();
        db.catalog_item_mut("Номенклатура", &item.key)
            .unwrap()
            .attrs
            .insert("Цена".into(), Value::Number(100.0));
        let mut schema = CompositionSchema::new(
            "Товары",
            "ВЫБРАТЬ Наименование, Цена ИЗ Номенклатура",
        );
        schema.settings.order = vec![crate::query::dcs::OrderItem::asc("Наименование")];
        let report = Report::new("Список: товаров", schema);
        let xml = report
            .export_spreadsheet_xml(&db, &BTreeMap::new())
            .unwrap();
        assert!(xml.contains("<?mso-application progid=\"Excel.Sheet\"?>"));
        assert!(xml.contains("<Worksheet ss:Name=\"Список_ товаров\">"));
        assert!(xml.contains("<Data ss:Type=\"String\">Демо-товар</Data>"));
        assert!(xml.contains("<Data ss:Type=\"String\">100</Data>"));

        let dir = std::env::temp_dir().join(format!(
            "remove1c-report-xml-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("report.xml");
        report
            .save_spreadsheet_xml(&db, &BTreeMap::new(), &path)
            .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), xml);
        let _ = std::fs::remove_dir_all(&dir);

        let table = ReportTable::with_columns(["Колонка"]);
        let dir = std::env::temp_dir().join(format!(
            "remove1c-report-table-xml-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("table.xml");
        table
            .save_spreadsheet_xml_with_sheet_name(&path, "Данные")
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            table.to_spreadsheet_xml_with_sheet_name("Данные")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn styled_report_table_honors_dcs_appearance_in_html_spreadsheet_and_csv() {
        use crate::query::dcs::{Comparison, FilterItem, FilterTree};
        let result = CompositionResult {
            columns: vec!["Товар".into(), "Цена".into(), "Скрытая".into()],
            rows: vec![
                vec![
                    Value::String("Альфа".into()),
                    Value::Number(150.0),
                    Value::String("x".into()),
                ],
                vec![
                    Value::String("Бета".into()),
                    Value::Number(60.0),
                    Value::String("y".into()),
                ],
            ],
        };
        let settings = Settings {
            report_appearance: Appearance {
                italic: Some(true),
                ..Default::default()
            },
            appearance: vec![
                crate::query::dcs::AppearanceRule {
                    fields: vec!["Цена".into()],
                    filter: Some(FilterTree::Leaf(FilterItem::new(
                        "Цена",
                        Comparison::Ge,
                        Value::Number(100.0),
                    ))),
                    appearance: Appearance {
                        color: Some("#FF0000".into()),
                        background: Some("#FFFF00".into()),
                        bold: Some(true),
                        horizontal_align: Some("Right".into()),
                        vertical_align: Some("Center".into()),
                        format: Some("ЧДЦ=2".into()),
                        ..Default::default()
                    },
                },
                crate::query::dcs::AppearanceRule {
                    fields: vec!["Скрытая".into()],
                    filter: None,
                    appearance: Appearance {
                        hidden: Some(true),
                        ..Default::default()
                    },
                },
                crate::query::dcs::AppearanceRule {
                    fields: vec!["Товар".into()],
                    filter: Some(FilterTree::Leaf(FilterItem::new(
                        "Товар",
                        Comparison::Eq,
                        Value::String("Бета".into()),
                    ))),
                    appearance: Appearance {
                        text: Some("скрыто".into()),
                        ..Default::default()
                    },
                },
            ],
            ..Default::default()
        };
        let styled = StyledReportTable::from_composition(&result, &settings);
        assert_eq!(styled.table.columns, vec!["Товар", "Цена", "Скрытая"]);
        assert_eq!(styled.table.rows[0], vec!["Альфа", "150.00", "x"]);
        assert_eq!(styled.table.rows[1], vec!["скрыто", "60", "y"]);
        assert!(styled.appearance.is_column_hidden(2));

        // HTML: colors/alignment/bold on the matching cell, italic base,
        // hidden column removed, replacement text and format applied.
        let html = styled.to_html_with_title("Отчёт");
        assert!(html.contains("color:#FF0000"), "{}", html);
        assert!(html.contains("background-color:#FFFF00"));
        assert!(html.contains("font-weight:bold"));
        assert!(html.contains("font-style:italic"));
        assert!(html.contains("text-align:right"));
        assert!(html.contains("vertical-align:middle"));
        assert!(html.contains(">150.00</td>"));
        assert!(html.contains(">скрыто</td>"));
        assert!(html.contains("<th>Товар</th><th>Цена</th></tr>"));
        assert!(!html.contains("<th>Скрытая</th>"));
        assert!(!html.contains(">x</td>"));
        // Only the first data row carries the red bold style.
        assert_eq!(html.matches("color:#FF0000").count(), 1);

        // SpreadsheetML: one Dcs style with color/interior/bold/alignment,
        // hidden column absent, formatted texts.
        let xml = styled.to_spreadsheet_xml_with_sheet_name("Отчёт");
        assert!(xml.contains("ss:Color=\"#FF0000\""), "{}", xml);
        assert!(xml.contains("ss:Color=\"#FFFF00\""));
        assert!(xml.contains("ss:Bold=\"1\""));
        assert!(xml.contains("ss:Horizontal=\"Right\""));
        assert!(xml.contains("ss:Vertical=\"Center\""));
        assert!(xml.contains("ss:Italic=\"1\""));
        assert!(xml.contains(">150.00</Data>"));
        assert!(xml.contains(">скрыто</Data>"));
        assert!(!xml.contains("Скрытая"));
        assert!(!xml.contains(">x</Data>"));

        // CSV: visible columns only, styled texts.
        let csv = styled.to_csv();
        assert_eq!(
            csv,
            "\u{feff}Товар,Цена\r\nАльфа,150.00\r\nскрыто,60\r\n"
        );
        let visible = styled.visible_table();
        assert_eq!(visible.columns, vec!["Товар", "Цена"]);
        assert_eq!(
            visible.rows,
            vec![vec!["Альфа", "150.00"], vec!["скрыто", "60"]]
        );
    }

    #[test]
    fn styled_report_table_hides_rows_and_blanks_single_cells() {
        use crate::query::dcs::{AppearanceRule, Comparison, FilterItem, FilterTree};
        let result = CompositionResult {
            columns: vec!["А".into(), "Б".into(), "В".into()],
            rows: vec![
                vec![Value::Number(1.0), Value::Number(2.0), Value::Number(3.0)],
                vec![Value::Number(4.0), Value::Number(5.0), Value::Number(6.0)],
                vec![Value::Number(7.0), Value::Number(8.0), Value::Number(9.0)],
            ],
        };
        let settings = Settings {
            appearance: vec![
                // Every column of the row with А = 4 is hidden -> row hidden.
                AppearanceRule {
                    fields: Vec::new(),
                    filter: Some(FilterTree::Leaf(FilterItem::new(
                        "А",
                        Comparison::Eq,
                        Value::Number(4.0),
                    ))),
                    appearance: Appearance {
                        hidden: Some(true),
                        ..Default::default()
                    },
                },
                // Only cell (0, "Б") hidden: the column stays, that cell is
                // blanked in the first row.
                AppearanceRule {
                    fields: vec!["Б".into()],
                    filter: Some(FilterTree::Leaf(FilterItem::new(
                        "А",
                        Comparison::Eq,
                        Value::Number(1.0),
                    ))),
                    appearance: Appearance {
                        hidden: Some(true),
                        ..Default::default()
                    },
                },
            ],
            ..Default::default()
        };
        let styled = StyledReportTable::from_composition(&result, &settings);
        assert_eq!(styled.appearance.hidden_rows, vec![false, true, false]);
        assert_eq!(
            styled.appearance.hidden_columns,
            vec![false, false, false]
        );
        let html = styled.to_html();
        assert!(html.contains("<td>1</td><td></td><td>3</td>"), "{}", html);
        assert!(html.contains("<td>7</td><td>8</td><td>9</td>"));
        assert!(!html.contains(">4</td>"));
        assert_eq!(styled.to_csv(), "\u{feff}А,Б,В\r\n1,,3\r\n7,8,9\r\n");
    }

    #[test]
    fn appearance_format_presentation_subset() {
        assert_eq!(format_presentation(&Value::Number(12.5), "ЧДЦ=2"), "12.50");
        assert_eq!(format_presentation(&Value::Number(7.0), "ЧДЦ=0"), "7");
        assert_eq!(
            format_presentation(&Value::Number(12.5), "ЧДЦ=2; ЧРД=,"),
            "12,50"
        );
        assert_eq!(format_presentation(&Value::Number(12.5), "ДФ=dd.MM.yyyy"), "12.5");
        assert_eq!(
            format_presentation(
                &Value::Date("21.12.2026 09:05:07".into()),
                "ДФ=dd.MM.yyyy HH:mm"
            ),
            "21.12.2026 09:05"
        );
        assert_eq!(
            format_presentation(&Value::Date("21.12.2026".into()), "ДФ=yyyy-MM-dd"),
            "2026-12-21"
        );
        assert_eq!(format_presentation(&Value::Number(3.0), "БС=3"), "3");
        let appearance = Appearance {
            text: Some("заменено".into()),
            format: Some("ЧДЦ=1".into()),
            ..Default::default()
        };
        assert_eq!(
            appearance_value_text(&Value::Number(2.34), &appearance),
            "заменено"
        );
        let formatted = Appearance {
            format: Some("ЧДЦ=1".into()),
            ..Default::default()
        };
        assert_eq!(
            appearance_value_text(&Value::Number(2.34), &formatted),
            "2.3"
        );
        assert_eq!(appearance_value_text(&Value::Bool(true), &formatted), "Да");
        assert!(appearance_css(&Appearance {
            color: Some("expression(evil)".into()),
            bold: Some(true),
            horizontal_align: Some("Center".into()),
            ..Default::default()
        })
        .contains("font-weight:bold"));
        // Unsupported color syntax is dropped from the inline CSS.
        assert_eq!(
            appearance_css(&Appearance {
                color: Some("expression(evil)".into()),
                horizontal_align: Some("Center".into()),
                ..Default::default()
            }),
            "text-align:center"
        );
    }
}
