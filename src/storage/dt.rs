//! Reader for 1C infobase dumps (`.dt`).
//!
//! A `.dt` file starts with the 9-byte signature `1CIBDmpF3` (the last digit is
//! the format version) followed by one continuous raw DEFLATE stream. Inflating
//! it yields 1C's compiled bracket notation: a sequence of top-level lists,
//! each describing one part of the infobase:
//!
//! * service lists such as `[CompatibilityMode, 80316]` or
//!   `[CustomFlag, IndexCompatibility, 1]`;
//! * file stores `[Folder, Config, row, row, ...]` (`Config`, `ConfigSave`,
//!   `ConfigCas`, `Params`, `Files`, `DepotFiles`) where every row is
//!   `[0, [1, filename, 1, creation, 1, modified, 1, 0, 1, size, 1,
//!   [0, chunk, chunk, ...]]]` and the chunks concatenate to the stored bytes;
//! * `[UsersSpr, ...]` and finally `[Database, ...]` with the `DBSchema` and
//!   every table row of the infobase.
//!
//! The token stream uses tag bytes: the low 5 bits are the tag, bit 6 closes a
//! list, bit 7 is a comma and bit 5 opens a list. Tags cover small digits
//! (`0x01..0x0A` = `0..9`), `u8`/`u16`/`u32`/`i64` numbers (`0x0B..0x11`),
//! GUIDs (`0x15`), UTF-16 strings (`0x17..0x19`) and byte strings
//! (`0x1A..0x1C`).
//!
//! [`DtReader::read_folder`] streams the whole dump and keeps only the rows of
//! one file store, so a multi-GB `.dt` never has to be inflated into memory.
//! The `Database` section (all data rows) is skipped token by token.

use std::collections::{HashMap, VecDeque};
use std::io::{BufReader, Read};

use super::deflate::Inflater;

/// A value of the DT tag stream (lists nest arbitrarily).
#[derive(Debug, Clone, PartialEq)]
pub enum DtValue {
    Num(i64),
    Str(String),
    Bin(Vec<u8>),
    Guid([u8; 16]),
    List(Vec<DtValue>),
}

/// One row of a file store: the stored file name and its bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct DtEntry {
    pub name: String,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Open,
    Close,
    Value(DtValue),
}

/// Everything read from one pass over a `.dt` dump.
#[derive(Debug, Default)]
pub struct DtSections {
    /// Rows of the requested file stores, keyed by store name.
    pub folders: HashMap<String, Vec<DtEntry>>,
    /// `DBSchema` value from the `DataBase` section (`[version, [count, table...]]`).
    pub database_schema: Option<DtValue>,
}

/// Streaming token reader over a `.dt` dump.
pub struct DtReader<R: Read> {
    src: BufReader<Inflater<R>>,
    queue: VecDeque<Token>,
}

impl<R: Read> DtReader<R> {
    /// Opens a `.dt` stream: verifies the `1CIBDmpF<version>` signature and
    /// positions the inflater right after it.
    pub fn new(mut src: R) -> Result<Self, String> {
        let mut header = [0u8; 9];
        src.read_exact(&mut header)
            .map_err(|e| format!("DT header: {}", e))?;
        if &header[..8] != b"1CIBDmpF" || !header[8].is_ascii_digit() {
            return Err(format!(
                "not a DT dump: signature {:?}",
                String::from_utf8_lossy(&header)
            ));
        }
        Ok(DtReader {
            src: BufReader::new(Inflater::new(src)),
            queue: VecDeque::new(),
        })
    }

    fn read_byte(&mut self) -> Result<Option<u8>, String> {
        let mut byte = [0u8; 1];
        match self.src.read(&mut byte) {
            Ok(0) => Ok(None),
            Ok(_) => Ok(Some(byte[0])),
            Err(e) => Err(e.to_string()),
        }
    }

    fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), String> {
        self.src.read_exact(buf).map_err(|e| e.to_string())
    }

    fn read_u8(&mut self) -> Result<u8, String> {
        let mut b = [0u8; 1];
        self.read_exact(&mut b)?;
        Ok(b[0])
    }

    fn read_u16(&mut self) -> Result<u16, String> {
        let mut b = [0u8; 2];
        self.read_exact(&mut b)?;
        Ok(u16::from_le_bytes(b))
    }

    fn read_u32(&mut self) -> Result<u32, String> {
        let mut b = [0u8; 4];
        self.read_exact(&mut b)?;
        Ok(u32::from_le_bytes(b))
    }

    fn read_u64(&mut self) -> Result<u64, String> {
        let mut b = [0u8; 8];
        self.read_exact(&mut b)?;
        Ok(u64::from_le_bytes(b))
    }

    fn read_utf16(&mut self, chars: usize) -> Result<String, String> {
        let mut units = Vec::with_capacity(chars);
        for _ in 0..chars {
            units.push(self.read_u16()?);
        }
        Ok(String::from_utf16_lossy(&units))
    }

    /// Reads one tag byte, queueing the list/comma flags it carries and the
    /// value payload it introduces. Returns false at end of stream.
    fn read_tag(&mut self) -> Result<bool, String> {
        let Some(byte) = self.read_byte()? else {
            return Ok(false);
        };
        if byte & 0x20 != 0 {
            self.queue.push_back(Token::Close);
        }
        // Bit 0x80 is a comma between list items; the structure does not need it.
        if byte & 0x40 != 0 {
            self.queue.push_back(Token::Open);
        }
        let value = match byte & 0x1F {
            0x00 => None, // NOP: the byte carried only flags
            digit @ 0x01..=0x0A => Some(DtValue::Num((digit - 1) as i64)),
            0x0B => Some(DtValue::Num(self.read_u8()? as i64)),
            0x0C => Some(DtValue::Num(-(self.read_u8()? as i64))),
            0x0D => Some(DtValue::Num(self.read_u16()? as i64)),
            0x0E => Some(DtValue::Num(-(self.read_u16()? as i64))),
            0x0F => Some(DtValue::Num(self.read_u32()? as i64)),
            0x10 => Some(DtValue::Num(-(self.read_u32()? as i64))),
            0x11 => Some(DtValue::Num(self.read_u64()? as i64)),
            0x15 => {
                let mut guid = [0u8; 16];
                self.read_exact(&mut guid)?;
                Some(DtValue::Guid(guid))
            }
            // 0x16 only toggles quoting when the value is rendered as text.
            0x16 => None,
            0x17 => {
                let chars = self.read_u8()? as usize;
                Some(DtValue::Str(self.read_utf16(chars)?))
            }
            0x18 => {
                let chars = self.read_u16()? as usize;
                Some(DtValue::Str(self.read_utf16(chars)?))
            }
            0x19 => {
                let chars = self.read_u64()? as usize;
                Some(DtValue::Str(self.read_utf16(chars)?))
            }
            0x1A => {
                let len = self.read_u8()? as usize;
                let mut data = vec![0u8; len];
                self.read_exact(&mut data)?;
                Some(DtValue::Bin(data))
            }
            0x1B => {
                let len = self.read_u16()? as usize;
                let mut data = vec![0u8; len];
                self.read_exact(&mut data)?;
                Some(DtValue::Bin(data))
            }
            0x1C => {
                let len = self.read_u64()? as usize;
                let mut data = vec![0u8; len];
                self.read_exact(&mut data)?;
                Some(DtValue::Bin(data))
            }
            other => return Err(format!("unsupported DT tag 0x{:02X}", other)),
        };
        if let Some(value) = value {
            self.queue.push_back(Token::Value(value));
        }
        Ok(true)
    }

    fn next_token(&mut self) -> Result<Option<Token>, String> {
        loop {
            if let Some(token) = self.queue.pop_front() {
                return Ok(Some(token));
            }
            if !self.read_tag()? {
                return Ok(None);
            }
        }
    }

    /// Consumes tokens to the end of the list that was just opened and
    /// discards them (used for the huge `Database` section).
    fn skip_list(&mut self) -> Result<(), String> {
        let mut depth = 1usize;
        while depth > 0 {
            match self.next_token()? {
                None => return Err("unexpected end of DT stream".to_string()),
                Some(Token::Open) => depth += 1,
                Some(Token::Close) => depth -= 1,
                Some(Token::Value(_)) => {}
            }
        }
        Ok(())
    }

    /// Collects the list that was just opened into a [`DtValue::List`].
    fn collect_list(&mut self) -> Result<DtValue, String> {
        let mut stack: Vec<Vec<DtValue>> = vec![Vec::new()];
        loop {
            match self.next_token()? {
                None => return Err("unexpected end of DT stream".to_string()),
                Some(Token::Open) => stack.push(Vec::new()),
                Some(Token::Value(value)) => stack
                    .last_mut()
                    .expect("list stack never empty")
                    .push(value),
                Some(Token::Close) => {
                    let items = stack.pop().expect("list stack never empty");
                    if let Some(parent) = stack.last_mut() {
                        parent.push(DtValue::List(items));
                    } else {
                        return Ok(DtValue::List(items));
                    }
                }
            }
        }
    }

    /// Reads the next element of the current list: a scalar value or a
    /// complete nested list.
    fn next_element(&mut self) -> Result<Option<DtValue>, String> {
        match self.next_token()? {
            None => Ok(None),
            Some(Token::Value(value)) => Ok(Some(value)),
            Some(Token::Open) => Ok(Some(self.collect_list()?)),
            Some(Token::Close) => Err("unexpected list close in DT stream".to_string()),
        }
    }

    /// Streams the dump once and returns the rows of every requested file
    /// store (`Config`, `Params`, `Files`, ...). Every other top-level
    /// section, including the `Database` data, is skipped without being kept
    /// in memory.
    pub fn read_folders(self, tables: &[&str]) -> Result<HashMap<String, Vec<DtEntry>>, String> {
        Ok(self.read_sections(tables, false)?.folders)
    }

    /// Like [`DtReader::read_folders`], but also captures the `DBSchema`
    /// value that opens the `DataBase` section. Since `DataBase` is the last
    /// section of a dump, reading returns as soon as the schema is captured.
    pub fn read_folders_with_schema(
        self,
        tables: &[&str],
    ) -> Result<DtSections, String> {
        self.read_sections(tables, true)
    }

    fn read_sections(mut self, tables: &[&str], want_schema: bool) -> Result<DtSections, String> {
        let mut result = DtSections::default();
        loop {
            match self.next_token()? {
                None => return Ok(result),
                Some(Token::Open) => {
                    let first = self.next_element()?;
                    if want_schema
                        && matches!(&first, Some(DtValue::Bin(b)) if b == b"DataBase")
                    {
                        // `[DataBase, [DBSchema, table data...]]`: keep the
                        // schema and stop - the table data is not needed.
                        if self.next_token()? == Some(Token::Open)
                            && self.next_token()? == Some(Token::Open)
                        {
                            result.database_schema = Some(self.collect_list()?);
                        }
                        return Ok(result);
                    }
                    let second = self.next_element()?;
                    let is_folder = matches!(&first, Some(DtValue::Bin(b)) if b == b"Folder");
                    let folder_name = match &second {
                        Some(DtValue::Bin(b)) => Some(String::from_utf8_lossy(b).into_owned()),
                        Some(DtValue::Str(s)) => Some(s.clone()),
                        _ => None,
                    };
                    let wanted = folder_name
                        .as_deref()
                        .filter(|name| is_folder && tables.contains(name));
                    if let Some(name) = wanted {
                        let entries = result.folders.entry(name.to_string()).or_default();
                        // Rows are wrapped in one list: `[0, row, row, ...]`.
                        if self.next_token()? != Some(Token::Open) {
                            return Err("DT folder has no row list".to_string());
                        }
                        loop {
                            match self.next_token()? {
                                None => return Err("unterminated DT folder".to_string()),
                                Some(Token::Close) => break,
                                Some(Token::Open) => {
                                    let row = self.collect_list()?;
                                    if let DtValue::List(items) = row {
                                        if let Some(entry) = entry_from_row(items) {
                                            entries.push(entry);
                                        }
                                    }
                                }
                                Some(Token::Value(_)) => {}
                            }
                        }
                        // Consume the folder's closing token.
                        if self.next_token()? != Some(Token::Close) {
                            return Err("unterminated DT folder".to_string());
                        }
                    } else if want_schema
                        && matches!(&first, Some(DtValue::Bin(b)) if b == b"DataBase")
                    {
                        // `[DataBase, DBSchema, table data...]`: keep the schema
                        // and stop - the table data is not needed.
                        if let Some(schema) = second {
                            result.database_schema = Some(schema);
                        }
                        return Ok(result);
                    } else {
                        self.skip_list()?;
                    }
                }
                Some(token) => {
                    return Err(format!("unexpected DT token at top level: {:?}", token))
                }
            }
        }
    }

    /// Convenience wrapper for a single file store.
    pub fn read_folder(self, table: &str) -> Result<Vec<DtEntry>, String> {
        Ok(self
            .read_folders(&[table])?
            .remove(table)
            .unwrap_or_default())
    }

    /// Streams the `DataBase` section and calls `visit` for every row of
    /// every table, in `DBSchema` order (the table index is the position in
    /// the schema). Rows are decoded into per-field values: `None` for a null
    /// field, otherwise the field value (binary fields are concatenated into
    /// one [`DtValue::Bin`]).
    pub fn read_database<F>(mut self, mut visit: F) -> Result<Vec<String>, String>
    where
        F: FnMut(usize, Vec<Option<DtValue>>) -> Result<(), String>,
    {
        loop {
            match self.next_token()? {
                None => return Ok(Vec::new()),
                Some(Token::Open) => {
                    let first = self.next_element()?;
                    if !matches!(&first, Some(DtValue::Bin(b)) if b == b"DataBase") {
                        self.skip_list()?;
                        continue;
                    }
                    // `[DataBase, [DBSchema, table0, table1, ...]]`.
                    if self.next_token()? != Some(Token::Open) {
                        return Err("DataBase section has no container list".to_string());
                    }
                    let schema = match self.next_token()? {
                        Some(Token::Open) => self.collect_list()?,
                        Some(Token::Close) => return Ok(Vec::new()),
                        other => {
                            return Err(format!("unexpected DataBase schema token {:?}", other))
                        }
                    };
                    let names = schema_table_names(&schema);
                    let mut index = 0usize;
                    loop {
                        match self.next_token()? {
                            None => return Err("unterminated DataBase section".to_string()),
                            Some(Token::Close) => return Ok(names),
                            Some(Token::Open) => {
                                self.read_table_rows(index, &mut visit)?;
                                index += 1;
                            }
                            Some(Token::Value(_)) => {}
                        }
                    }
                }
                Some(token) => {
                    return Err(format!("unexpected DT token at top level: {:?}", token))
                }
            }
        }
    }

    /// Reads one table list `[0, row, row, ...]` (already opened).
    fn read_table_rows<F>(&mut self, index: usize, visit: &mut F) -> Result<(), String>
    where
        F: FnMut(usize, Vec<Option<DtValue>>) -> Result<(), String>,
    {
        loop {
            match self.next_token()? {
                None => return Err("unterminated DT table".to_string()),
                Some(Token::Close) => return Ok(()),
                Some(Token::Open) => {
                    let row = self.collect_list()?;
                    if let DtValue::List(items) = row {
                        visit(index, decode_row(&items))?;
                    }
                }
                Some(Token::Value(_)) => {}
            }
        }
    }
}

/// Table names in `DBSchema` order: `[version, [count, table...]]`, each table
/// starting with its name (a string or an ASCII byte string).
fn schema_table_names(schema: &DtValue) -> Vec<String> {
    let Some(top) = (match schema {
        DtValue::List(items) => items.as_slice(),
        _ => return Vec::new(),
    })
    .get(1) else {
        return Vec::new();
    };
    let Some(entries) = (match top {
        DtValue::List(items) => items.as_slice(),
        _ => return Vec::new(),
    })
    .get(1..)
    else {
        return Vec::new();
    };
    entries
        .iter()
        .map(|table| match table {
            DtValue::List(items) => match items.first() {
                Some(DtValue::Str(s)) => s.clone(),
                Some(DtValue::Bin(b)) => String::from_utf8_lossy(b).into_owned(),
                _ => String::new(),
            },
            _ => String::new(),
        })
        .collect()
}

/// Splits a row into field values: each field is `0` (null, one element) or
/// `1, value` (two elements). Binary values are `[0, chunk, chunk, ...]` and
/// are concatenated into a single [`DtValue::Bin`].
fn decode_row(items: &[DtValue]) -> Vec<Option<DtValue>> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < items.len() {
        let flag = match &items[i] {
            DtValue::Num(n) => *n,
            _ => {
                out.push(Some(items[i].clone()));
                i += 1;
                continue;
            }
        };
        if flag == 0 {
            out.push(None);
            i += 1;
        } else if i + 1 < items.len() {
            out.push(Some(simplify_value(&items[i + 1])));
            i += 2;
        } else {
            out.push(None);
            i += 1;
        }
    }
    out
}

fn simplify_value(value: &DtValue) -> DtValue {
    if let DtValue::List(items) = value {
        if matches!(items.first(), Some(DtValue::Num(0))) {
            let mut data = Vec::new();
            for item in items.iter().skip(1) {
                match item {
                    DtValue::Bin(bytes) => data.extend_from_slice(bytes),
                    DtValue::Num(n) if (0..=255).contains(n) => data.push(*n as u8),
                    _ => {}
                }
            }
            return DtValue::Bin(data);
        }
    }
    value.clone()
}

/// Converts a DT date/time value (tenths of milliseconds since 0001-01-01)
/// into the 1C display form `ДД.ММ.ГГГГ ЧЧ:ММ:СС`.
pub fn ticks_to_date(ticks: i64) -> String {
    let tenth_ms = ticks.max(0);
    let ms = tenth_ms / 10;
    let secs = ms / 1000;
    let days = secs / 86_400;
    let rem = secs % 86_400;
    // Ticks count from 0001-01-01; `civil_from_days` counts from 1970-01-01.
    let (y, mo, d) = civil_from_days(days - 719_162);
    format!(
        "{:02}.{:02}.{:04} {:02}:{:02}:{:02}",
        d,
        mo,
        y,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Howard Hinnant's `civil_from_days` inverse of [`days_from_civil`].
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Extracts `(name, data)` from a file-store row
/// `[1, name, 1, created, 1, modified, 1, 0, 1, size, 1, [0, chunk...]]`.
///
/// Consumes the row so that a single-chunk payload can be moved into the
/// entry without an extra copy (real CONFIG `.0` resources are large and
/// often stored as one chunk).
fn entry_from_row(row: Vec<DtValue>) -> Option<DtEntry> {
    let mut name = None;
    let mut data = None;
    for (index, value) in row.into_iter().enumerate() {
        if index == 1 {
            name = Some(match value {
                DtValue::Bin(bytes) => match String::from_utf8(bytes) {
                    Ok(s) => s,
                    Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
                },
                DtValue::Str(s) => s,
                _ => return None,
            });
            continue;
        }
        if let DtValue::List(items) = value {
            if matches!(items.first(), Some(DtValue::Num(0))) {
                let mut out = Vec::new();
                for chunk in items.into_iter().skip(1) {
                    match chunk {
                        DtValue::Bin(bytes) => {
                            if out.is_empty() {
                                out = bytes;
                            } else {
                                out.extend_from_slice(&bytes);
                            }
                        }
                        // A single byte may be encoded as a plain number.
                        DtValue::Num(n) if (0..=255).contains(&n) => out.push(n as u8),
                        _ => {}
                    }
                }
                data = Some(out);
            }
        }
    }
    let name = name?;
    Some(DtEntry {
        name,
        data: data.unwrap_or_default(),
    })
}

/// Convenience wrapper: opens a `.dt` stream and returns the rows of `table`.
pub fn read_dt_folder<R: Read>(src: R, table: &str) -> Result<Vec<DtEntry>, String> {
    DtReader::new(src)?.read_folder(table)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::deflate::encode;

    fn open(out: &mut Vec<u8>) {
        out.push(0x40);
    }

    fn close(out: &mut Vec<u8>) {
        out.push(0x20);
    }

    fn num(out: &mut Vec<u8>, n: i64) {
        out.push(0x11);
        out.extend_from_slice(&n.to_le_bytes());
    }

    fn bin(out: &mut Vec<u8>, bytes: &[u8]) {
        if bytes.len() <= 255 {
            out.push(0x1A);
            out.push(bytes.len() as u8);
        } else {
            out.push(0x1B);
            out.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
        }
        out.extend_from_slice(bytes);
    }

    fn row(out: &mut Vec<u8>, name: &str, chunks: &[&[u8]]) {
        open(out);
        num(out, 1);
        bin(out, name.as_bytes());
        num(out, 1);
        num(out, 0); // creation
        num(out, 1);
        num(out, 0); // modified
        num(out, 1);
        num(out, 0);
        num(out, 1);
        num(out, chunks.iter().map(|c| c.len()).sum::<usize>() as i64);
        num(out, 1);
        open(out);
        num(out, 0);
        for chunk in chunks {
            bin(out, chunk);
        }
        close(out); // data list
        close(out); // row
    }

    fn folder(out: &mut Vec<u8>, table: &str, rows: impl FnOnce(&mut Vec<u8>)) {
        open(out);
        bin(out, b"Folder");
        bin(out, table.as_bytes());
        // All rows of the file store live in one list: `[0, row, row, ...]`.
        open(out);
        num(out, 0);
        rows(out);
        close(out);
        close(out);
    }

    fn sample_dump() -> Vec<u8> {
        let mut tokens = Vec::new();
        // A scalar service list.
        open(&mut tokens);
        bin(&mut tokens, b"CompatibilityMode");
        num(&mut tokens, 80316);
        close(&mut tokens);
        folder(&mut tokens, "Config", |out| {
            row(out, "root", &[b"abc", b"def"]);
            row(out, "0002161a-1fb0-43bf-b737-cee25eedf8be", &[b"\x7b\xbf"]);
        });
        folder(&mut tokens, "Params", |out| {
            row(out, "DBNames", &[b"not-a-config-row"]);
        });
        // The database section must be skipped, not collected; its first
        // element is the DBSchema.
        open(&mut tokens);
        bin(&mut tokens, b"DataBase");
        open(&mut tokens);
        open(&mut tokens); // DBSchema: version 0, 0 tables
        num(&mut tokens, 0);
        open(&mut tokens);
        num(&mut tokens, 0);
        close(&mut tokens);
        close(&mut tokens);
        open(&mut tokens); // a table's data
        num(&mut tokens, 0);
        open(&mut tokens); // row
        num(&mut tokens, 1);
        num(&mut tokens, 7);
        num(&mut tokens, 1);
        bin(&mut tokens, b"abc");
        num(&mut tokens, 0);
        close(&mut tokens);
        close(&mut tokens);
        close(&mut tokens);
        close(&mut tokens);
        [b"1CIBDmpF3".as_slice(), encode(&tokens).as_slice()].concat()
    }

    #[test]
    fn reads_the_database_schema_from_a_streamed_dump() {
        let dump = sample_dump();
        let sections = DtReader::new(dump.as_slice())
            .unwrap()
            .read_folders_with_schema(&["Config"])
            .expect("read sections");
        assert_eq!(sections.folders["Config"].len(), 2);
        assert_eq!(
            sections.database_schema,
            Some(DtValue::List(vec![
                DtValue::Num(0),
                DtValue::List(vec![DtValue::Num(0)])
            ]))
        );

        // Without the schema request the database section is skipped whole.
        let folders = DtReader::new(dump.as_slice())
            .unwrap()
            .read_folders(&["Config"])
            .expect("read folders");
        assert_eq!(folders["Config"].len(), 2);
    }

    #[test]
    fn reads_a_folder_from_a_streamed_dump() {
        let dump = sample_dump();
        let entries = read_dt_folder(dump.as_slice(), "Config").expect("read Config folder");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "root");
        assert_eq!(entries[0].data, b"abcdef");
        assert_eq!(entries[1].name, "0002161a-1fb0-43bf-b737-cee25eedf8be");
        assert_eq!(entries[1].data, b"\x7b\xbf");

        let params = read_dt_folder(dump.as_slice(), "Params").expect("read Params folder");
        assert_eq!(params.len(), 1);
        assert_eq!(params[0].name, "DBNames");
    }

    #[test]
    fn loads_configuration_metadata_from_a_dt_dump() {
        let object_guid = "11111111-1111-1111-1111-111111111111";
        let type_guid = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
        let object_text = r#"{1,{54,TYPE_GUID,TYPE_GUID,TYPE_GUID,{0,{1,{0,0,OBJECT_GUID},"ТоварыТест",{1,"ru","Товары тест"},"",0,0,00000000-0000-0000-0000-000000000000,0}},0,0,0,0,0},0,0,0,0,0,1,{TYPE_GUID,0,{}}}"#
            .replace("TYPE_GUID", type_guid)
            .replace("OBJECT_GUID", object_guid);
        let payload = encode(object_text.as_bytes());

        let mut tokens = Vec::new();
        folder(&mut tokens, "Config", |out| {
            row(out, "root", &[&payload]);
            row(out, "object", &[&payload[..10], &payload[10..]]);
        });
        // Trailing database section with real rows must be skipped.
        open(&mut tokens);
        bin(&mut tokens, b"Database");
        open(&mut tokens);
        num(&mut tokens, 0);
        close(&mut tokens);
        close(&mut tokens);

        // Sanity: the compressed body must inflate back to the exact tokens.
        let body = encode(&tokens);
        let dump = [b"1CIBDmpF3".as_slice(), body.as_slice()].concat();
        assert_eq!(
            crate::storage::deflate::inflate_raw(&body).expect("one-shot inflate"),
            tokens
        );
        let mut raw = Vec::new();
        std::io::Read::read_to_end(&mut Inflater::new(body.as_slice()), &mut raw)
            .expect("inflate outer DT stream");
        assert_eq!(raw, tokens);

        let entries = read_dt_folder(dump.as_slice(), "Config").expect("read Config folder");
        assert_eq!(entries.len(), 2);
        let config = crate::meta::loader::load_configuration_from_dt(dump.as_slice())
            .expect("load configuration from DT");
        let object = config.object("ТоварыТест").expect("object");
        assert_eq!(object.kind, crate::meta::ObjectKind::Catalog);
    }

    #[test]
    fn streams_database_rows() {
        let dump = sample_dump();
        let mut rows = Vec::new();
        let names = DtReader::new(dump.as_slice())
            .unwrap()
            .read_database(|index, row| {
                rows.push((index, row));
                Ok(())
            })
            .expect("read database");
        assert!(names.is_empty(), "sample schema has no tables");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, 0);
        assert_eq!(
            rows[0].1,
            vec![
                Some(DtValue::Num(7)),
                Some(DtValue::Bin(b"abc".to_vec())),
                None
            ]
        );
    }

    #[test]
    fn converts_dt_ticks_to_display_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(-719_162), (1, 1, 1));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
        assert_eq!(ticks_to_date(0), "01.01.0001 00:00:00");
        assert_eq!(ticks_to_date(719_162 * 86_400 * 10_000), "01.01.1970 00:00:00");
        assert_eq!(
            ticks_to_date((19_723 + 719_162) * 86_400 * 10_000 + (13 * 3600 + 45 * 60 + 30) * 10_000),
            "01.01.2024 13:45:30"
        );
    }

    #[test]
    fn missing_folder_yields_no_entries() {
        let dump = sample_dump();
        let entries = read_dt_folder(dump.as_slice(), "Files").expect("read Files folder");
        assert!(entries.is_empty());
    }

    #[test]
    fn rejects_non_dt_stream() {
        assert!(read_dt_folder(b"not a dt".as_slice(), "Config").is_err());
    }

    #[test]
    fn rejects_unsupported_tag() {
        // 0x12 is an unknown tag in the documented stream.
        let mut tokens = Vec::new();
        open(&mut tokens);
        tokens.push(0x12);
        close(&mut tokens);
        let dump = [b"1CIBDmpF3".as_slice(), encode(&tokens).as_slice()].concat();
        assert!(read_dt_folder(dump.as_slice(), "Config").is_err());
    }
}
