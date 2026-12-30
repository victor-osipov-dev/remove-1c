//! Rows of external data tables and their query interface.
//!
//! Provider data (COM/ODBC/HTTP) is loaded into an [`ExternalTableData`], a
//! columnar row set matching an [`ExternalTable`] from
//! [`crate::meta::external`]. The rows are exposed as a [`QueryResult`], so the
//! whole composition pipeline ([`crate::query::dcs`]) works on external data:
//! filtering, calculated fields, grouping and totals.

use super::dcs::{compose, CompositionResult, FilterItem, OrderItem, Settings};
use super::QueryResult;
use crate::core::Value;
use crate::meta::external::ExternalDataSource;
use std::fmt;

/// Loaded rows of one external table.
#[derive(Debug, Clone, PartialEq)]
pub struct ExternalTableData {
    pub source: String,
    pub table: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
}

impl ExternalTableData {
    pub fn new(
        source: impl Into<String>,
        table: impl Into<String>,
        columns: Vec<String>,
    ) -> Self {
        Self {
            source: source.into(),
            table: table.into(),
            columns,
            rows: Vec::new(),
        }
    }

    /// Builds an empty row set from the metadata of `table` in `source`.
    /// Returns `None` when the source or table is unknown.
    pub fn from_meta(source: &ExternalDataSource, table: &str) -> Option<Self> {
        let table = source.table(table)?;
        Some(Self::new(
            source.name.clone(),
            table.name.clone(),
            table.column_names(),
        ))
    }

    pub fn column_index(&self, name: &str) -> Option<usize> {
        let wanted = name.to_lowercase();
        self.columns
            .iter()
            .position(|c| c.to_lowercase() == wanted)
    }

    /// Appends a row; its length must match the columns.
    pub fn push_row(&mut self, row: Vec<Value>) -> Result<(), ExternalDataError> {
        if row.len() != self.columns.len() {
            return Err(ExternalDataError::ColumnCount {
                expected: self.columns.len(),
                got: row.len(),
            });
        }
        self.rows.push(row);
        Ok(())
    }

    /// Appends a row, filling missing trailing values with `Неопределено` and
    /// ignoring extra ones (tolerant provider loading).
    pub fn push_row_lenient(&mut self, mut row: Vec<Value>) {
        row.truncate(self.columns.len());
        while row.len() < self.columns.len() {
            row.push(Value::Undefined);
        }
        self.rows.push(row);
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The rows as a query result (usable by `query::dcs` and the report
    /// pipeline).
    pub fn as_query_result(&self) -> QueryResult {
        QueryResult {
            columns: self.columns.clone(),
            rows: self.rows.clone(),
        }
    }

    /// Loads a CSV file into rows typed according to the table metadata.
    /// Delimiter (`,` or `;`) is auto-detected; quoted fields with doubled
    /// quotes are supported; an optional header matching the column names is
    /// skipped.
    pub fn load_csv(
        source: &ExternalDataSource,
        table: &str,
        path: &std::path::Path,
    ) -> Result<Self, ExternalDataError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| ExternalDataError::Io(format!("{}: {}", path.display(), e)))?;
        Self::load_csv_text(source, table, &text)
    }

    /// Loads CSV over HTTP (plain `http://host[:port]/path`, Connection:
    /// close). The response body is parsed into typed rows by invoking
    /// [`ExternalTableData::load_csv_text`].
    pub fn load_http_csv(
        source: &ExternalDataSource,
        table: &str,
        url: &str,
    ) -> Result<Self, ExternalDataError> {
        let body = http_get_text(url)?;
        Self::load_csv_text(source, table, &body)
    }

    /// Parses CSV text (auto-detected `,`/`;`, quoted fields) into typed rows
    /// according to the metadata of `table` in `source`.
    pub fn load_csv_text(
        source: &ExternalDataSource,
        table: &str,
        text: &str,
    ) -> Result<Self, ExternalDataError> {
        let meta = source
            .table(table)
            .ok_or_else(|| ExternalDataError::Io(format!("unknown external table {}", table)))?;
        let mut data = Self::from_meta(source, table)
            .ok_or_else(|| ExternalDataError::Io(format!("unknown external table {}", table)))?;
        let text = text.trim_start_matches('\u{feff}');
        let delimiter = detect_delimiter(text);
        let mut records = parse_csv_records(text, delimiter);
        if let Some(first) = records.first() {
            let is_header = first.len() == data.columns.len()
                && first.iter().zip(&data.columns).all(|(cell, column)| {
                    cell.trim().eq_ignore_ascii_case(column)
                });
            if is_header {
                records.remove(0);
            }
        }
        for record in records {
            let mut row = Vec::with_capacity(data.columns.len());
            for (index, field) in meta.fields.iter().enumerate() {
                let cell = record.get(index).map(|s| s.trim()).unwrap_or("");
                row.push(parse_external_cell(cell, &field.ty));
            }
            data.push_row(row)?;
        }
        Ok(data)
    }

    /// Loads rows from an ODBC data source (Windows `odbc32.dll`) executing
    /// `sql` on `source.connection` and mapping result columns to the table's
    /// metadata fields. Columns are read in metadata order with
    /// `SQLGetData(SQL_C_WCHAR)` and converted to typed [`Value`]s.
    #[cfg(windows)]
    pub fn load_odbc(
        source: &ExternalDataSource,
        table: &str,
        sql: &str,
    ) -> Result<Self, ExternalDataError> {
        use std::ffi::c_void;
        use std::ptr::null_mut;

        #[link(name = "odbc32")]
        extern "system" {
            fn SQLAllocHandle(
                handle_type: i16,
                input_handle: *mut c_void,
                output_handle: *mut *mut c_void,
            ) -> i16;
            fn SQLSetEnvAttr(
                environment_handle: *mut c_void,
                attribute: i32,
                value: *mut c_void,
                string_length: i32,
            ) -> i16;
            fn SQLDriverConnectW(
                connection_handle: *mut c_void,
                window_handle: *mut c_void,
                in_connection: *const u16,
                in_length: i16,
                out_connection: *mut u16,
                out_length: i16,
                out_len_ptr: *mut i16,
                completion: u16,
            ) -> i16;
            fn SQLExecDirectW(
                statement_handle: *mut c_void,
                statement: *const u16,
                text_length: i32,
            ) -> i16;
            fn SQLNumResultCols(statement_handle: *mut c_void, count: *mut i16) -> i16;
            fn SQLFetch(statement_handle: *mut c_void) -> i16;
            fn SQLGetData(
                statement_handle: *mut c_void,
                column_number: u16,
                target_type: i16,
                target_value: *mut c_void,
                buffer_length: isize,
                str_len_or_ind: *mut isize,
            ) -> i16;
            fn SQLDisconnect(connection_handle: *mut c_void) -> i16;
            fn SQLFreeHandle(handle_type: i16, handle: *mut c_void) -> i16;
            fn SQLGetDiagRecW(
                handle_type: i16,
                handle: *mut c_void,
                record_number: i16,
                sql_state: *mut u16,
                native_error: *mut i32,
                message_text: *mut u16,
                buffer_length: i16,
                text_length: *mut i16,
            ) -> i16;
        }
        const SQL_HANDLE_ENV: i16 = 1;
        const SQL_HANDLE_DBC: i16 = 2;
        const SQL_HANDLE_STMT: i16 = 3;
        const SQL_ATTR_ODBC_VERSION: i32 = 200;
        const SQL_OV_ODBC3: *mut c_void = 3usize as *mut c_void;
        const SQL_DRIVER_NOPROMPT: u16 = 0;
        const SQL_NTS: i16 = -3;
        const SQL_C_WCHAR: i16 = -8;
        const SQL_NULL_DATA: isize = -1;
        const SQL_NO_DATA: i16 = 100;
        let ok = |rc: i16| rc == 0 || rc == 1;

        let meta = source
            .table(table)
            .ok_or_else(|| ExternalDataError::Io(format!("unknown external table {}", table)))?;
        let mut data = Self::from_meta(source, table)
            .ok_or_else(|| ExternalDataError::Io(format!("unknown external table {}", table)))?;
        let wide = |text: &str| -> Vec<u16> {
            text.encode_utf16().chain(std::iter::once(0)).collect()
        };
        let mut env: *mut c_void = null_mut();
        let mut dbc: *mut c_void = null_mut();
        let mut stmt: *mut c_void = null_mut();
        let diag = |handle_type: i16, handle: *mut c_void| -> String {
            unsafe {
                let mut state = [0u16; 6];
                let mut native_error = 0i32;
                let mut message = [0u16; 512];
                let mut text_len = 0i16;
                let rc = SQLGetDiagRecW(
                    handle_type,
                    handle,
                    1,
                    state.as_mut_ptr(),
                    &mut native_error,
                    message.as_mut_ptr(),
                    message.len() as i16,
                    &mut text_len,
                );
                if ok(rc) && text_len >= 0 {
                    format!(
                        "{} ({}): {}",
                        String::from_utf16_lossy(&state[..5]),
                        native_error,
                        String::from_utf16_lossy(&message[..(text_len as usize).min(message.len())])
                    )
                } else {
                    String::new()
                }
            }
        };
        let result = (|| -> Result<(), ExternalDataError> {
            unsafe {
                let rc = SQLAllocHandle(SQL_HANDLE_ENV, null_mut(), &mut env);
                if !ok(rc) {
                    return Err(ExternalDataError::Io(format!("ODBC SQLAllocHandle(ENV) failed: {}", rc)));
                }
                let rc = SQLSetEnvAttr(env, SQL_ATTR_ODBC_VERSION, SQL_OV_ODBC3, 0);
                if !ok(rc) {
                    return Err(ExternalDataError::Io(format!("ODBC SQLSetEnvAttr failed: {}", rc)));
                }
                let rc = SQLAllocHandle(SQL_HANDLE_DBC, env, &mut dbc);
                if !ok(rc) {
                    return Err(ExternalDataError::Io(format!("ODBC SQLAllocHandle(DBC) failed: {}", rc)));
                }
                let connection = wide(&source.connection);
                let mut out_connection = [0u16; 1024];
                let mut out_len: i16 = 0;
                let rc = SQLDriverConnectW(
                    dbc,
                    null_mut(),
                    connection.as_ptr(),
                    SQL_NTS,
                    out_connection.as_mut_ptr(),
                    out_connection.len() as i16,
                    &mut out_len,
                    SQL_DRIVER_NOPROMPT,
                );
                if !ok(rc) {
                    return Err(ExternalDataError::Io(format!(
                        "ODBC SQLDriverConnect failed: {} {}",
                        rc,
                        diag(SQL_HANDLE_DBC, dbc)
                    )));
                }
                let rc = SQLAllocHandle(SQL_HANDLE_STMT, dbc, &mut stmt);
                if !ok(rc) {
                    return Err(ExternalDataError::Io(format!("ODBC SQLAllocHandle(STMT) failed: {}", rc)));
                }
                let query = wide(sql);
                let rc = SQLExecDirectW(stmt, query.as_ptr(), -3);
                if !ok(rc) {
                    return Err(ExternalDataError::Io(format!(
                        "ODBC SQLExecDirect failed: {} {}",
                        rc,
                        diag(SQL_HANDLE_STMT, stmt)
                    )));
                }
                let mut cols: i16 = 0;
                let rc = SQLNumResultCols(stmt, &mut cols);
                if !ok(rc) || (cols as usize) < meta.fields.len() {
                    return Err(ExternalDataError::Io(format!(
                        "ODBC result has {} columns, expected {}",
                        cols,
                        meta.fields.len()
                    )));
                }
                loop {
                    let rc = SQLFetch(stmt);
                    if rc == SQL_NO_DATA {
                        break;
                    }
                    if !ok(rc) {
                        return Err(ExternalDataError::Io(format!("ODBC SQLFetch failed: {}", rc)));
                    }
                    let mut row = Vec::with_capacity(meta.fields.len());
                    for (index, field) in meta.fields.iter().enumerate() {
                        let mut buffer = [0u16; 4096];
                        let mut indicator: isize = 0;
                        let rc = SQLGetData(
                            stmt,
                            (index + 1) as u16,
                            SQL_C_WCHAR,
                            buffer.as_mut_ptr() as *mut c_void,
                            (buffer.len() * 2) as isize,
                            &mut indicator,
                        );
                        if !ok(rc) {
                            return Err(ExternalDataError::Io(format!(
                                "ODBC SQLGetData failed: {}",
                                rc
                            )));
                        }
                        if indicator == SQL_NULL_DATA {
                            row.push(Value::Undefined);
                            continue;
                        }
                        let chars = if indicator >= 0 {
                            ((indicator as usize) / 2).min(buffer.len())
                        } else {
                            buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len())
                        };
                        let text = String::from_utf16_lossy(&buffer[..chars]);
                        let text = text.trim_end_matches('\0').trim();
                        row.push(parse_external_cell(text, &field.ty));
                    }
                    data.push_row(row)?;
                }
            }
            Ok(())
        })();
        unsafe {
            if !stmt.is_null() {
                SQLFreeHandle(SQL_HANDLE_STMT, stmt);
            }
            if !dbc.is_null() {
                SQLDisconnect(dbc);
                SQLFreeHandle(SQL_HANDLE_DBC, dbc);
            }
            if !env.is_null() {
                SQLFreeHandle(SQL_HANDLE_ENV, env);
            }
        }
        result?;
        Ok(data)
    }

    /// ODBC is implemented on Windows only; other platforms report an error.
    #[cfg(not(windows))]
    pub fn load_odbc(
        source: &ExternalDataSource,
        table: &str,
        _sql: &str,
    ) -> Result<Self, ExternalDataError> {
        if source.table(table).is_none() {
            return Err(ExternalDataError::Io(format!(
                "unknown external table {}",
                table
            )));
        }
        Err(ExternalDataError::Io(
            "ODBC provider is only available on Windows".to_string(),
        ))
    }

    /// Loads a JSON file (array of objects keyed by column names, array of
    /// positional arrays, or `{"rows":[...]}`/`data`/`items`/`records`).
    pub fn load_json(
        source: &ExternalDataSource,
        table: &str,
        path: &std::path::Path,
    ) -> Result<Self, ExternalDataError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| ExternalDataError::Io(format!("{}: {}", path.display(), e)))?;
        Self::load_json_text(source, table, &text)
    }

    /// Loads JSON over HTTP (plain `http://host[:port]/path`), typed by table metadata.
    pub fn load_http_json(
        source: &ExternalDataSource,
        table: &str,
        url: &str,
    ) -> Result<Self, ExternalDataError> {
        let body = http_get_text(url)?;
        Self::load_json_text(source, table, &body)
    }

    /// Parses JSON text into typed rows according to the metadata of `table`
    /// in `source`. Accepts a top-level JSON array, a single object row, or an
    /// object wrapping the row array under `rows`/`data`/`items`/`records`.
    pub fn load_json_text(
        source: &ExternalDataSource,
        table: &str,
        text: &str,
    ) -> Result<Self, ExternalDataError> {
        let meta = source
            .table(table)
            .ok_or_else(|| ExternalDataError::Io(format!("unknown external table {}", table)))?;
        let mut data = Self::from_meta(source, table)
            .ok_or_else(|| ExternalDataError::Io(format!("unknown external table {}", table)))?;
        let value = JsonParser::new(text.trim_start_matches('\u{feff}')).parse()?;
        let items: Vec<JsonValue> = match value {
            JsonValue::Array(items) => items,
            JsonValue::Object(pairs) => {
                let wrapper = pairs.iter().find_map(|(key, value)| {
                    let is_wrapper = ["rows", "data", "items", "records"]
                        .iter()
                        .any(|w| key.eq_ignore_ascii_case(w));
                    match (is_wrapper, value) {
                        (true, JsonValue::Array(items)) => Some(items.clone()),
                        _ => None,
                    }
                });
                match wrapper {
                    Some(items) => items,
                    None => vec![JsonValue::Object(pairs)],
                }
            }
            _ => {
                return Err(ExternalDataError::Parse(
                    "JSON root must be an array or object".into(),
                ))
            }
        };
        for item in items {
            let mut row = Vec::with_capacity(meta.fields.len());
            match &item {
                JsonValue::Object(pairs) => {
                    for field in &meta.fields {
                        let value = pairs
                            .iter()
                            .find(|(key, _)| key.eq_ignore_ascii_case(&field.name))
                            .map(|(_, value)| json_to_value(value, &field.ty))
                            .unwrap_or(Value::Undefined);
                        row.push(value);
                    }
                }
                JsonValue::Array(values) => {
                    for (index, field) in meta.fields.iter().enumerate() {
                        let value = values
                            .get(index)
                            .map(|value| json_to_value(value, &field.ty))
                            .unwrap_or(Value::Undefined);
                        row.push(value);
                    }
                }
                _ => {
                    return Err(ExternalDataError::Parse(
                        "JSON row must be an object or array".into(),
                    ))
                }
            }
            data.push_row(row)?;
        }
        Ok(data)
    }

    /// Runs composition settings (filter, calculated fields, grouping,
    /// aggregates, order) over the external rows.
    pub fn compose(&self, settings: &Settings) -> CompositionResult {
        compose(&self.as_query_result(), settings)
    }

    /// Convenience: filter and order the rows.
    pub fn select(&self, filter: Vec<FilterItem>, order: Vec<OrderItem>) -> CompositionResult {
        self.compose(&Settings {
            filter,
            order,
            ..Default::default()
        })
    }
}

/// Error while loading external rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalDataError {
    ColumnCount { expected: usize, got: usize },
    /// Provider/file loading error or unknown table.
    Io(String),
    /// Malformed provider data (e.g. unterminated CSV quote).
    Parse(String),
}

fn detect_delimiter(text: &str) -> char {
    let first_line = text.lines().next().unwrap_or("");
    let semicolons = first_line.matches(';').count();
    let commas = first_line.matches(',').count();
    if semicolons > commas {
        ';'
    } else {
        ','
    }
}

fn parse_csv_records(text: &str, delimiter: char) -> Vec<Vec<String>> {
    let mut records = Vec::new();
    let mut record = Vec::new();
    let mut field = String::new();
    let mut chars = text.chars().peekable();
    let mut in_quotes = false;
    let mut any_field = false;
    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(c);
            }
            continue;
        }
        match c {
            '"' if field.is_empty() => {
                in_quotes = true;
                any_field = true;
            }
            c if c == delimiter => {
                record.push(std::mem::take(&mut field));
                any_field = true;
            }
            '\r' => {}
            '\n' => {
                if any_field || !field.is_empty() {
                    record.push(std::mem::take(&mut field));
                    records.push(std::mem::take(&mut record));
                    any_field = false;
                }
            }
            _ => {
                field.push(c);
                any_field = true;
            }
        }
    }
    if any_field || !field.is_empty() {
        record.push(field);
        records.push(record);
    }
    records
}

fn http_get_text(url: &str) -> Result<String, ExternalDataError> {
    use std::io::{Read, Write};
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| ExternalDataError::Io(format!("unsupported URL (only http://): {}", url)))?;
    let (host_port, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, "/"),
    };
    if host_port.is_empty() {
        return Err(ExternalDataError::Io(format!("empty host in {}", url)));
    }
    let addr = if host_port.contains(':') {
        host_port.to_string()
    } else {
        format!("{}:80", host_port)
    };
    let mut stream = std::net::TcpStream::connect(&addr)
        .map_err(|e| ExternalDataError::Io(format!("connect {}: {}", addr, e)))?;
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        path, host_port
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|e| ExternalDataError::Io(format!("request {}: {}", url, e)))?;
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .map_err(|e| ExternalDataError::Io(format!("response {}: {}", url, e)))?;
    let (headers, body) = response
        .split_once("\r\n\r\n")
        .ok_or_else(|| ExternalDataError::Parse(format!("malformed HTTP response from {}", url)))?;
    let status = headers.lines().next().unwrap_or("");
    if !status.starts_with("HTTP/1.") || !status.contains(" 200") {
        return Err(ExternalDataError::Io(format!(
            "HTTP error from {}: {}",
            url, status
        )));
    }
    Ok(body.to_string())
}

#[derive(Debug, Clone, PartialEq)]
enum JsonValue {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

struct JsonParser<'a> {
    text: &'a str,
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(text: &'a str) -> Self {
        Self { text, pos: 0 }
    }

    fn rest(&self) -> &'a str {
        &self.text[self.pos..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn skip_ws(&mut self) {
        while let Some(c) = self.peek() {
            if c.is_whitespace() {
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }
    }

    fn parse(mut self) -> Result<JsonValue, ExternalDataError> {
        let value = self.parse_value()?;
        self.skip_ws();
        if !self.rest().is_empty() {
            return Err(self.error("trailing characters after JSON value"));
        }
        Ok(value)
    }

    fn error(&self, message: &str) -> ExternalDataError {
        ExternalDataError::Parse(format!("{} at byte {}", message, self.pos))
    }

    fn parse_value(&mut self) -> Result<JsonValue, ExternalDataError> {
        self.skip_ws();
        match self.peek() {
            Some('{') => self.parse_object(),
            Some('[') => self.parse_array(),
            Some('"') => self.parse_string().map(JsonValue::String),
            Some('t') => self.expect_literal("true", JsonValue::Bool(true)),
            Some('f') => self.expect_literal("false", JsonValue::Bool(false)),
            Some('n') => self.expect_literal("null", JsonValue::Null),
            Some(c) if c == '-' || c.is_ascii_digit() => self.parse_number(),
            Some(_) => Err(self.error("unexpected JSON token")),
            None => Err(self.error("unexpected end of JSON")),
        }
    }

    fn expect_literal(
        &mut self,
        literal: &str,
        value: JsonValue,
    ) -> Result<JsonValue, ExternalDataError> {
        if self.rest().starts_with(literal) {
            self.pos += literal.len();
            Ok(value)
        } else {
            Err(self.error("invalid JSON literal"))
        }
    }

    fn parse_string(&mut self) -> Result<String, ExternalDataError> {
        if self.peek() != Some('"') {
            return Err(self.error("expected string"));
        }
        self.pos += 1;
        let mut out = String::new();
        loop {
            let Some(c) = self.peek() else {
                return Err(self.error("unterminated string"));
            };
            self.pos += c.len_utf8();
            match c {
                '"' => return Ok(out),
                '\\' => {
                    let Some(escape) = self.peek() else {
                        return Err(self.error("unterminated escape"));
                    };
                    self.pos += escape.len_utf8();
                    match escape {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'b' => out.push('\u{8}'),
                        'f' => out.push('\u{c}'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'u' => {
                            let code = self.parse_hex4()?;
                            if (0xD800..=0xDBFF).contains(&code) {
                                if self.rest().starts_with("\\u") {
                                    self.pos += 2;
                                    let low = self.parse_hex4()?;
                                    if (0xDC00..=0xDFFF).contains(&low) {
                                        let cp = 0x10000
                                            + (((code - 0xD800) as u32) << 10)
                                            + (low - 0xDC00) as u32;
                                        out.push(
                                            char::from_u32(cp).unwrap_or('\u{FFFD}'),
                                        );
                                    } else {
                                        out.push('\u{FFFD}');
                                    }
                                } else {
                                    out.push('\u{FFFD}');
                                }
                            } else {
                                out.push(char::from_u32(code as u32).unwrap_or('\u{FFFD}'));
                            }
                        }
                        _ => return Err(self.error("invalid escape sequence")),
                    }
                }
                c if (c as u32) < 0x20 => return Err(self.error("control character in string")),
                c => out.push(c),
            }
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, ExternalDataError> {
        let rest = self.rest();
        if rest.len() < 4 || !rest.as_bytes()[..4].iter().all(u8::is_ascii_hexdigit) {
            return Err(self.error("invalid \\u escape"));
        }
        let value = u16::from_str_radix(&rest[..4], 16)
            .map_err(|_| self.error("invalid \\u escape"))?;
        self.pos += 4;
        Ok(value)
    }

    fn parse_number(&mut self) -> Result<JsonValue, ExternalDataError> {
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e' | 'E') {
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }
        let text = &self.text[start..self.pos];
        text.parse::<f64>()
            .map(JsonValue::Number)
            .map_err(|_| self.error("invalid number"))
    }

    fn parse_array(&mut self) -> Result<JsonValue, ExternalDataError> {
        self.pos += 1;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(',') => self.pos += 1,
                Some(']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err(self.error("expected ',' or ']' in array")),
            }
        }
    }

    fn parse_object(&mut self) -> Result<JsonValue, ExternalDataError> {
        self.pos += 1;
        let mut pairs = Vec::new();
        self.skip_ws();
        if self.peek() == Some('}') {
            self.pos += 1;
            return Ok(JsonValue::Object(pairs));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(':') {
                return Err(self.error("expected ':' after object key"));
            }
            self.pos += 1;
            let value = self.parse_value()?;
            pairs.push((key, value));
            self.skip_ws();
            match self.peek() {
                Some(',') => self.pos += 1,
                Some('}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(pairs));
                }
                _ => return Err(self.error("expected ',' or '}' in object")),
            }
        }
    }
}

fn json_to_value(value: &JsonValue, ty: &crate::meta::TypeDef) -> Value {
    use crate::meta::TypeDef;
    match value {
        JsonValue::Null => Value::Undefined,
        JsonValue::Bool(flag) => Value::Bool(*flag),
        JsonValue::Number(number) => match ty {
            TypeDef::String { .. } => Value::String(number.to_string()),
            _ => Value::Number(*number),
        },
        JsonValue::String(text) => parse_external_cell(text.trim(), ty),
        JsonValue::Array(_) | JsonValue::Object(_) => Value::Undefined,
    }
}

fn parse_external_cell(cell: &str, ty: &crate::meta::TypeDef) -> Value {
    use crate::meta::TypeDef;
    if cell.is_empty() {
        return Value::Undefined;
    }
    match ty {
        TypeDef::Number { .. } => Value::Number(
            cell.replace(',', ".")
                .replace(' ', "")
                .parse::<f64>()
                .unwrap_or(0.0),
        ),
        TypeDef::Boolean => {
            let lower = cell.to_lowercase();
            Value::Bool(matches!(
                lower.as_str(),
                "1" | "true" | "истина" | "да" | "yes"
            ))
        }
        TypeDef::Date | TypeDef::DateOnly => Value::Date(cell.to_string()),
        _ => Value::String(cell.to_string()),
    }
}

impl fmt::Display for ExternalDataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExternalDataError::ColumnCount { expected, got } => write!(
                f,
                "row has {} value(s), table has {} column(s)",
                got, expected
            ),
            ExternalDataError::Io(message) => write!(f, "external source I/O: {}", message),
            ExternalDataError::Parse(message) => write!(f, "external source parse error: {}", message),
        }
    }
}

impl std::error::Error for ExternalDataError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::external::{ExternalConnectionKind, ExternalField, ExternalTable};
    use crate::meta::TypeDef;

    fn s(value: &str) -> Value {
        Value::String(value.into())
    }

    fn n(value: f64) -> Value {
        Value::Number(value)
    }

    fn source() -> ExternalDataSource {
        ExternalDataSource::new("ВнешняяБаза", ExternalConnectionKind::Odbc, "dsn=ext")
            .with_table(
                ExternalTable::new("Товары")
                    .with_field(ExternalField::new(
                        "Наименование",
                        TypeDef::String { length: 100 },
                    ))
                    .with_field(ExternalField::new("Цена", TypeDef::Number { length: 15, precision: 2 })),
            )
    }

    fn data() -> ExternalTableData {
        let mut data = ExternalTableData::from_meta(&source(), "товары").unwrap();
        data.push_row(vec![s("А"), n(100.0)]).unwrap();
        data.push_row(vec![s("Б"), n(250.0)]).unwrap();
        data.push_row(vec![s("В"), n(50.0)]).unwrap();
        data
    }

    #[test]
    fn rows_convert_to_query_result() {
        let data = data();
        assert_eq!(data.columns, vec!["Наименование", "Цена"]);
        assert_eq!(data.len(), 3);
        assert_eq!(data.column_index("цена"), Some(1));
        let result = data.as_query_result();
        assert_eq!(result.columns, data.columns);
        assert_eq!(result.rows.len(), 3);

        assert!(ExternalTableData::from_meta(&source(), "Нет").is_none());
    }

    fn json_source() -> ExternalDataSource {
        ExternalDataSource::new("JSONSource", ExternalConnectionKind::Http, "http://localhost")
            .with_table(
                ExternalTable::new("Items")
                    .with_field(ExternalField::new("Name", TypeDef::String { length: 50 }))
                    .with_field(ExternalField::new("Price", TypeDef::Number { length: 15, precision: 2 }))
                    .with_field(ExternalField::new("Active", TypeDef::Boolean))
                    .with_field(ExternalField::new("Added", TypeDef::Date)),
            )
    }

    #[test]
    fn loads_json_text_objects_arrays_and_files() {
        let src = json_source();
        let text = r#"[{"Name":"\u0422\u043e\u0432\u0430\u0440","Price":100.5,"Active":true,"Added":"2026-01-02"},{"name":"B","price":"250","active":false,"added":null},{"Name":"C"}]"#;
        let data = ExternalTableData::load_json_text(&src, "Items", text).expect("json");
        assert_eq!(data.len(), 3);
        assert_eq!(
            data.rows[0],
            vec![
                Value::String("Товар".into()),
                Value::Number(100.5),
                Value::Bool(true),
                Value::Date("2026-01-02".into()),
            ]
        );
        assert_eq!(
            data.rows[1],
            vec![
                Value::String("B".into()),
                Value::Number(250.0),
                Value::Bool(false),
                Value::Undefined,
            ]
        );
        assert_eq!(
            data.rows[2],
            vec![
                Value::String("C".into()),
                Value::Undefined,
                Value::Undefined,
                Value::Undefined,
            ]
        );

        let wrapped = r#"{"rows":[[123,"10.5",true,"2026-02-03"]]}"#;
        let data = ExternalTableData::load_json_text(&src, "Items", wrapped).expect("wrapper");
        assert_eq!(
            data.rows[0],
            vec![
                Value::String("123".into()),
                Value::Number(10.5),
                Value::Bool(true),
                Value::Date("2026-02-03".into()),
            ]
        );

        let path = std::env::temp_dir().join(format!(
            "remove1c_external_{}.json",
            std::process::id()
        ));
        std::fs::write(&path, r#"[{"Name":"Файл","Price":7}]"#).unwrap();
        let from_file = ExternalTableData::load_json(&src, "Items", &path).expect("json file");
        let _ = std::fs::remove_file(&path);
        assert_eq!(from_file.len(), 1);
        assert_eq!(from_file.rows[0][0], Value::String("Файл".into()));
        assert_eq!(from_file.rows[0][1], Value::Number(7.0));

        assert!(matches!(
            ExternalTableData::load_json_text(&src, "Items", "[{"),
            Err(ExternalDataError::Parse(_))
        ));
    }

    #[test]
    fn row_length_is_validated_or_padded() {
        let mut data = data();
        assert_eq!(
            data.push_row(vec![s("Г")]),
            Err(ExternalDataError::ColumnCount {
                expected: 2,
                got: 1
            })
        );
        data.push_row_lenient(vec![s("Г")]);
        assert_eq!(data.rows.last().unwrap(), &vec![s("Г"), Value::Undefined]);
        data.push_row_lenient(vec![s("Д"), n(1.0), s("лишнее")]);
        assert_eq!(data.rows.last().unwrap(), &vec![s("Д"), n(1.0)]);
        assert_eq!(data.len(), 5);
    }

    #[test]
    fn loads_csv_file_with_header_types_and_quotes() {
        let source = source();
        let path = std::env::temp_dir().join(format!(
            "remove1c_external_{}.csv",
            std::process::id()
        ));
        std::fs::write(
            &path,
            "Наименование;Цена\n\"Товар \"\"А\"\"\";100,5\nТовар Б;250\n",
        )
        .unwrap();
        let data = ExternalTableData::load_csv(&source, "Товары", &path).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(data.columns, vec!["Наименование", "Цена"]);
        assert_eq!(data.rows.len(), 2);
        assert_eq!(data.rows[0][0], s("Товар \"А\""));
        assert_eq!(data.rows[0][1], n(100.5));
        assert_eq!(data.rows[1][0], s("Товар Б"));
        assert_eq!(data.rows[1][1], n(250.0));
    }

    #[test]
    fn loads_csv_over_http_from_local_server() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            let body = "Наименование;Цена\nТовар В;300\n";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).unwrap();
        });
        let source = source();
        let url = format!("http://{}/data.csv", addr);
        let data = ExternalTableData::load_http_csv(&source, "Товары", &url).unwrap();
        server.join().unwrap();
        assert_eq!(data.rows, vec![vec![s("Товар В"), n(300.0)]]);
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires the Windows Microsoft Text ODBC driver"]
    fn odbc_text_driver_reads_csv() {
        let dir = std::env::temp_dir().join(format!("remove1c_odbc_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("data.csv"), "name;price\r\nA;10\r\nB;20,5\r\n").unwrap();
        std::fs::write(
            dir.join("schema.ini"),
            "[data.csv]\r\nFormat=Delimited(;)\r\nColNameHeader=True\r\nCol1=name Text\r\nCol2=price Double\r\n",
        )
        .unwrap();
        let connection = format!(
            "Driver={{Microsoft Access Text Driver (*.txt, *.csv)}};Dbq={};Extensions=csv;",
            dir.display()
        );
        let source = ExternalDataSource::new("ext", ExternalConnectionKind::Odbc, connection).with_table(
            ExternalTable::new("data")
                .with_field(ExternalField::new("name", crate::meta::TypeDef::String { length: 20 }))
                .with_field(ExternalField::new(
                    "price",
                    crate::meta::TypeDef::Number { length: 15, precision: 2 },
                )),
        );
        let result = ExternalTableData::load_odbc(&source, "data", "SELECT name, price FROM data.csv");
        let _ = std::fs::remove_dir_all(&dir);
        let data = result.expect("ODBC text driver query");
        assert_eq!(data.rows.len(), 2);
        assert_eq!(data.rows[0][0], Value::String("A".into()));
        assert_eq!(data.rows[0][1], Value::Number(10.0));
        assert_eq!(data.rows[1][1], Value::Number(20.5));
    }

    #[test]
    fn odbc_unknown_table_is_reported_without_connecting() {
        let source = source();
        let err = ExternalTableData::load_odbc(&source, "НетТакойТаблицы", "SELECT 1").unwrap_err();
        assert!(matches!(err, ExternalDataError::Io(_)));
    }

    #[test]
    fn external_rows_go_through_dcs() {
        let data = data();
        let result = data.select(
            vec![FilterItem::new(
                "Цена",
                super::super::dcs::Comparison::Ge,
                n(100.0),
            )],
            vec![OrderItem::desc("Цена")],
        );
        assert_eq!(
            result.rows,
            vec![vec![s("Б"), n(250.0)], vec![s("А"), n(100.0)]]
        );

        let settings = Settings {
            grouping: vec!["Наименование".into()],
            aggregates: vec![super::super::dcs::Aggregate::new(
                "Цена",
                super::super::dcs::AggregateOp::Sum,
                "Итог",
            )],
            include_totals: true,
            ..Default::default()
        };
        let grouped = data.compose(&settings);
        assert_eq!(grouped.columns, vec!["Наименование", "Итог"]);
        assert_eq!(grouped.rows.len(), 4); // 3 groups + total
        assert_eq!(grouped.rows[3], vec![s(""), n(400.0)]);
    }
}
