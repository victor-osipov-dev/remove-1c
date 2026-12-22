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
use crate::query::dcs::{CompositionResult, CompositionSchema};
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
}
