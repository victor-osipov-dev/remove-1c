//! Reader and writer for 1C infobase dumps (`.dt`).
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
//!
//! [`DtDocument`], [`DtWriter`] and [`write_dt`] implement the inverse side:
//! they serialize service lists, file stores (`[Folder, name, [0, rows...]]`)
//! and the `[DataBase, [DBSchema, table...]]` section into the same compiled
//! token stream (compressed with raw DEFLATE after the `1CIBDmpF3` signature).
//! The section shapes are taken from what [`DtReader`] parses; real `.dt`
//! dumps use the same layouts (with open/close flags possibly packed into
//! neighbouring scalar tags, which the writer emits as separate flag bytes).

use std::collections::{HashMap, VecDeque};
use std::io::{BufReader, Read, Write};
use std::path::Path;

use flate2::write::DeflateEncoder;
use flate2::Compression;

use super::deflate::Inflater;

/// Signature written at the start of every `.dt` dump (format version 3,
/// matching the dumps accepted by [`DtReader::new`]).
pub const DT_SIGNATURE: &[u8; 9] = b"1CIBDmpF3";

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

    /// Collects every top-level value of the dump (all sections, including the
    /// `DataBase` table rows) into memory. Intended for verification tools and
    /// tests on small dumps; prefer [`DtReader::read_folders`] and
    /// [`DtReader::read_database`] for large files.
    pub fn read_all_values(mut self) -> Result<Vec<DtValue>, String> {
        let mut out = Vec::new();
        loop {
            match self.next_token()? {
                None => return Ok(out),
                Some(Token::Open) => out.push(self.collect_list()?),
                Some(Token::Value(value)) => out.push(value),
                Some(Token::Close) => {
                    return Err("unexpected list close at DT top level".to_string())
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

/// Converts the 1C display form `ДД.ММ.ГГГГ ЧЧ:ММ:СС` (the same text
/// [`ticks_to_date`] produces) back into DT date/time ticks: tenths of
/// milliseconds since 0001-01-01. Returns `None` for malformed dates.
pub fn date_to_ticks(text: &str) -> Option<i64> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let (date_part, time_part) = match text.split_once(|c| c == ' ' || c == 'T') {
        Some((date, time)) => (date, Some(time.trim())),
        None => (text, None),
    };
    let mut dp = date_part.split('.');
    let day: i64 = dp.next()?.parse().ok()?;
    let month: i64 = dp.next()?.parse().ok()?;
    let year: i64 = dp.next()?.parse().ok()?;
    if dp.next().is_some() || !(1..=12).contains(&month) || day < 1 {
        return None;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let days_in_month = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ][(month - 1) as usize];
    if day > days_in_month {
        return None;
    }
    let mut hour = 0i64;
    let mut minute = 0i64;
    let mut second = 0i64;
    if let Some(time) = time_part {
        if !time.is_empty() {
            let mut tp = time.split(':');
            hour = tp.next()?.parse().ok()?;
            minute = tp.next().unwrap_or("0").parse().ok()?;
            second = tp.next().unwrap_or("0").parse().ok()?;
            if tp.next().is_some() || hour > 23 || minute > 59 || second > 59 {
                return None;
            }
        }
    }
    // `days_from_civil` counts from 1970-01-01; DT ticks count from 0001-01-01.
    let days = days_from_civil(year, month, day) + 719_162;
    if days < 0 {
        return None;
    }
    Some((days * 86_400 + hour * 3600 + minute * 60 + second) * 10_000)
}

/// Howard Hinnant's `days_from_civil`: days since 1970-01-01.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

// ---------------------------------------------------------------------------
// Writer
// ---------------------------------------------------------------------------

const TAG_OPEN: u8 = 0x40;
const TAG_CLOSE: u8 = 0x20;

/// Encodes one value into the compiled-bracket token stream of a `.dt` dump:
/// lists become an open flag byte (`0x40`), their items, and a close flag byte
/// (`0x20`); scalars use the smallest tag that carries them. The output is the
/// exact inverse of the token decoder in [`DtReader`].
pub fn encode_dt_value(out: &mut Vec<u8>, value: &DtValue) {
    match value {
        DtValue::List(items) => {
            out.push(TAG_OPEN);
            for item in items {
                encode_dt_value(out, item);
            }
            out.push(TAG_CLOSE);
        }
        scalar => encode_dt_scalar(out, scalar),
    }
}

fn encode_dt_scalar(out: &mut Vec<u8>, value: &DtValue) {
    match value {
        DtValue::Num(n) => encode_dt_num(out, *n),
        DtValue::Str(s) => {
            let units: Vec<u16> = s.encode_utf16().collect();
            let len = units.len();
            if len <= u8::MAX as usize {
                out.push(0x17);
                out.push(len as u8);
            } else if len <= u16::MAX as usize {
                out.push(0x18);
                out.extend_from_slice(&(len as u16).to_le_bytes());
            } else {
                out.push(0x19);
                out.extend_from_slice(&(len as u64).to_le_bytes());
            }
            for unit in units {
                out.extend_from_slice(&unit.to_le_bytes());
            }
        }
        DtValue::Bin(bytes) => encode_dt_bin(out, bytes),
        DtValue::Guid(guid) => {
            out.push(0x15);
            out.extend_from_slice(guid);
        }
        DtValue::List(_) => unreachable!("lists are handled by encode_dt_value"),
    }
}

fn encode_dt_bin(out: &mut Vec<u8>, bytes: &[u8]) {
    let len = bytes.len();
    if len <= u8::MAX as usize {
        out.push(0x1A);
        out.push(len as u8);
    } else if len <= u16::MAX as usize {
        out.push(0x1B);
        out.extend_from_slice(&(len as u16).to_le_bytes());
    } else {
        out.push(0x1C);
        out.extend_from_slice(&(len as u64).to_le_bytes());
    }
    out.extend_from_slice(bytes);
}

fn encode_dt_num(out: &mut Vec<u8>, n: i64) {
    match n {
        0..=9 => out.push(0x01 + n as u8),
        10..=255 => {
            out.push(0x0B);
            out.push(n as u8);
        }
        -255..=-1 => {
            out.push(0x0C);
            out.push((-n) as u8);
        }
        256..=65_535 => {
            out.push(0x0D);
            out.extend_from_slice(&(n as u16).to_le_bytes());
        }
        -65_535..=-256 => {
            out.push(0x0E);
            out.extend_from_slice(&((-n) as u16).to_le_bytes());
        }
        65_536..=4_294_967_295 => {
            out.push(0x0F);
            out.extend_from_slice(&(n as u32).to_le_bytes());
        }
        -4_294_967_295..=-65_536 => {
            out.push(0x10);
            out.extend_from_slice(&((-n) as u32).to_le_bytes());
        }
        other => {
            out.push(0x11);
            out.extend_from_slice(&(other as u64).to_le_bytes());
        }
    }
}

/// One data-table slot of the `DataBase` section: rows of field values in
/// `DBSchema` field order (`None` is a null field; each table list is written
/// as `[0, row, row, ...]`).
pub type DtTable = Vec<Vec<Option<DtValue>>>;

/// A file store (`Config`, `Params`, ...) of `[Folder, <name>, [0, rows...]]`.
#[derive(Debug, Clone, PartialEq)]
pub struct DtFolder {
    pub name: String,
    pub entries: Vec<DtEntry>,
}

/// The `DataBase` section: the nested `DBSchema` value
/// (`[version, [count, table...]]`) followed by one row list per schema table
/// in flattened depth-first order.
#[derive(Debug, Clone, PartialEq)]
pub struct DtDatabase {
    pub schema: DtValue,
    pub tables: Vec<DtTable>,
}

/// A complete `.dt` dump: optional service lists, file stores and the
/// database section.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DtDocument {
    /// Leading service lists such as `[CompatibilityMode, 80316]`.
    pub services: Vec<DtValue>,
    /// File stores (`Config`, `Params`, ...).
    pub folders: Vec<DtFolder>,
    /// `DataBase` section with its `DBSchema` and table rows.
    pub database: Option<DtDatabase>,
}

impl DtDocument {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a service list `[<name> (byte string), values...]`.
    pub fn push_service(&mut self, name: &str, values: &[DtValue]) {
        let mut items = Vec::with_capacity(values.len() + 1);
        items.push(DtValue::Bin(name.as_bytes().to_vec()));
        items.extend_from_slice(values);
        self.services.push(DtValue::List(items));
    }

    /// Adds (or replaces) a file store with its entries.
    pub fn set_folder(&mut self, name: impl Into<String>, entries: Vec<DtEntry>) {
        let name = name.into();
        if let Some(existing) = self.folders.iter_mut().find(|f| f.name == name) {
            existing.entries = entries;
        } else {
            self.folders.push(DtFolder { name, entries });
        }
    }

    pub fn add_folder(&mut self, folder: DtFolder) {
        self.folders.push(folder);
    }

    /// Sets the `DataBase` section schema and table row lists.
    pub fn set_database(&mut self, schema: DtValue, tables: Vec<DtTable>) {
        self.database = Some(DtDatabase { schema, tables });
    }

    /// Encodes all sections into the uncompressed token stream (without the
    /// `1CIBDmpF3` header and without DEFLATE).
    pub fn encode_tokens(&self) -> Vec<u8> {
        let mut writer = DtWriter::new();
        self.write_sections(&mut writer);
        writer.into_tokens()
    }

    fn write_sections(&self, writer: &mut DtWriter) {
        for service in &self.services {
            writer.write_value(service);
        }
        for folder in &self.folders {
            writer.write_folder(&folder.name, &folder.entries);
        }
        if let Some(database) = &self.database {
            writer.write_database(&database.schema, &database.tables);
        }
    }

    /// Serializes the document as `.dt` bytes: the `1CIBDmpF3` signature
    /// followed by one raw DEFLATE stream of the token stream.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let result = self.write_to(&mut out);
        debug_assert!(result.is_ok(), "writing DT to Vec cannot fail");
        out
    }

    /// Streams the `.dt` document into `out`.
    pub fn write_to<W: Write>(&self, out: &mut W) -> Result<(), String> {
        let mut writer = DtWriter::new();
        self.write_sections(&mut writer);
        writer.finish_to(out)
    }

    /// Writes the `.dt` document to a file on disk.
    pub fn write_file(&self, path: &Path) -> Result<(), String> {
        let file = std::fs::File::create(path)
            .map_err(|e| format!("create DT {}: {}", path.display(), e))?;
        let mut out = std::io::BufWriter::new(file);
        self.write_to(&mut out)?;
        out.flush()
            .map_err(|e| format!("flush DT {}: {}", path.display(), e))
    }
}

/// Low-level streaming writer for the compiled-bracket token stream of a
/// `.dt` dump. Sections are appended in call order; [`DtWriter::finish`] adds
/// the signature and compresses the tokens with raw DEFLATE.
#[derive(Debug, Clone, Default)]
pub struct DtWriter {
    tokens: Vec<u8>,
}

impl DtWriter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(capacity: usize) -> Self {
        DtWriter {
            tokens: Vec::with_capacity(capacity),
        }
    }

    /// Encoded tokens written so far.
    pub fn tokens(&self) -> &[u8] {
        &self.tokens
    }

    /// Consumes the writer and returns the uncompressed token stream.
    pub fn into_tokens(self) -> Vec<u8> {
        self.tokens
    }

    /// Appends one top-level value (normally a [`DtValue::List`]).
    pub fn write_value(&mut self, value: &DtValue) {
        encode_dt_value(&mut self.tokens, value);
    }

    /// Appends a service list `[<name> (byte string), values...]`.
    pub fn write_service(&mut self, name: &str, values: &[DtValue]) {
        let mut items = Vec::with_capacity(values.len() + 1);
        items.push(DtValue::Bin(name.as_bytes().to_vec()));
        items.extend_from_slice(values);
        encode_dt_value(&mut self.tokens, &DtValue::List(items));
    }

    /// Appends a file store: `[Folder, <name>, [0, row, row, ...]]`, where
    /// every row is
    /// `[1, name, 1, creation, 1, modified, 1, 0, 1, size, 1, [0, chunks...]]`.
    pub fn write_folder(&mut self, name: &str, entries: &[DtEntry]) {
        let out = &mut self.tokens;
        out.push(TAG_OPEN);
        encode_dt_scalar(out, &DtValue::Bin(b"Folder".to_vec()));
        encode_dt_scalar(out, &DtValue::Bin(name.as_bytes().to_vec()));
        out.push(TAG_OPEN);
        encode_dt_num(out, 0);
        for entry in entries {
            out.push(TAG_OPEN);
            encode_dt_num(out, 1);
            encode_dt_scalar(out, &DtValue::Bin(entry.name.as_bytes().to_vec()));
            encode_dt_num(out, 1);
            encode_dt_num(out, 0); // creation time
            encode_dt_num(out, 1);
            encode_dt_num(out, 0); // modification time
            encode_dt_num(out, 1);
            encode_dt_num(out, 0); // attributes
            encode_dt_num(out, 1);
            encode_dt_num(out, entry.data.len() as i64);
            encode_dt_num(out, 1);
            out.push(TAG_OPEN);
            encode_dt_num(out, 0);
            if !entry.data.is_empty() {
                encode_dt_bin(out, &entry.data);
            }
            out.push(TAG_CLOSE);
            out.push(TAG_CLOSE);
        }
        out.push(TAG_CLOSE);
        out.push(TAG_CLOSE);
    }

    /// Appends the `DataBase` section:
    /// `[DataBase, [DBSchema, table0, table1, ...]]`; every table list is
    /// `[0, row, row, ...]` and every row is a sequence of field pairs
    /// (`0` for null, `1, value` otherwise; binary scalars are wrapped as
    /// `[0, chunk...]` like in real dumps).
    pub fn write_database(&mut self, schema: &DtValue, tables: &[DtTable]) {
        let out = &mut self.tokens;
        out.push(TAG_OPEN);
        encode_dt_scalar(out, &DtValue::Bin(b"DataBase".to_vec()));
        out.push(TAG_OPEN);
        encode_dt_value(out, schema);
        for table in tables {
            out.push(TAG_OPEN);
            encode_dt_num(out, 0);
            for row in table {
                out.push(TAG_OPEN);
                for field in row {
                    match field {
                        None => encode_dt_num(out, 0),
                        Some(value) => {
                            encode_dt_num(out, 1);
                            encode_dt_row_value(out, value);
                        }
                    }
                }
                out.push(TAG_CLOSE);
            }
            out.push(TAG_CLOSE);
        }
        out.push(TAG_CLOSE);
        out.push(TAG_CLOSE);
    }

    /// Finishes the dump: `1CIBDmpF3` + raw DEFLATE of the token stream.
    pub fn finish(self) -> Vec<u8> {
        let mut out = Vec::new();
        let result = write_dump(&mut out, &self.tokens);
        debug_assert!(result.is_ok(), "writing DT to Vec cannot fail");
        out
    }

    /// Finishes the dump into `out`: `1CIBDmpF3` + raw DEFLATE stream.
    pub fn finish_to<W: Write>(self, out: &mut W) -> Result<(), String> {
        write_dump(out, &self.tokens)
    }
}

/// Encodes a non-null field value of a table row. Binary blobs use the
/// documented chunk list `[0, chunk...]`; the reader concatenates the chunks
/// back into one [`DtValue::Bin`].
fn encode_dt_row_value(out: &mut Vec<u8>, value: &DtValue) {
    match value {
        DtValue::Bin(bytes) => {
            out.push(TAG_OPEN);
            encode_dt_num(out, 0);
            if !bytes.is_empty() {
                encode_dt_bin(out, bytes);
            }
            out.push(TAG_CLOSE);
        }
        other => encode_dt_value(out, other),
    }
}

fn write_dump<W: Write>(out: &mut W, tokens: &[u8]) -> Result<(), String> {
    out.write_all(DT_SIGNATURE)
        .map_err(|e| format!("DT header: {}", e))?;
    let mut encoder = DeflateEncoder::new(out, Compression::default());
    encoder
        .write_all(tokens)
        .map_err(|e| format!("DT compress: {}", e))?;
    encoder.finish().map_err(|e| format!("DT compress: {}", e))?;
    Ok(())
}

/// Serializes a [`DtDocument`] into `out`.
pub fn write_dt<W: Write>(document: &DtDocument, out: &mut W) -> Result<(), String> {
    document.write_to(out)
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

    #[test]
    fn encodes_scalar_values_with_minimal_tags() {
        fn encoded(value: DtValue) -> Vec<u8> {
            let mut out = Vec::new();
            encode_dt_value(&mut out, &value);
            out
        }
        assert_eq!(encoded(DtValue::Num(0)), vec![0x01]);
        assert_eq!(encoded(DtValue::Num(9)), vec![0x0A]);
        assert_eq!(encoded(DtValue::Num(10)), vec![0x0B, 10]);
        assert_eq!(encoded(DtValue::Num(255)), vec![0x0B, 255]);
        assert_eq!(encoded(DtValue::Num(256)), vec![0x0D, 0x00, 0x01]);
        assert_eq!(encoded(DtValue::Num(-1)), vec![0x0C, 1]);
        assert_eq!(encoded(DtValue::Num(-256)), vec![0x0E, 0x00, 0x01]);
        assert_eq!(encoded(DtValue::Num(65536)), vec![0x0F, 0x00, 0x00, 0x01, 0x00]);
        assert_eq!(encoded(DtValue::Num(-65536)), vec![0x10, 0x00, 0x00, 0x01, 0x00]);
        let mut large = vec![0x11];
        large.extend_from_slice(&(u32::MAX as i64 + 1).to_le_bytes());
        assert_eq!(encoded(DtValue::Num(u32::MAX as i64 + 1)), large);
        assert_eq!(encoded(DtValue::Guid([7; 16]))[0], 0x15);
        assert_eq!(encoded(DtValue::Str("abc".into()))[..2], [0x17, 3]);
        let mut medium = encoded(DtValue::Str("x".repeat(300)));
        assert_eq!(medium[..3], [0x18, 0x2C, 0x01]);
        medium.truncate(3);
        let mut big = encoded(DtValue::Str("x".repeat(70_000)));
        assert_eq!(big[..9], [0x19, 0x70, 0x11, 0x01, 0, 0, 0, 0, 0]);
        big.truncate(9);
        assert_eq!(encoded(DtValue::Bin(vec![1, 2]))[..2], [0x1A, 2]);
        assert_eq!(encoded(DtValue::Bin(vec![1; 300]))[..3], [0x1B, 0x2C, 0x01]);
        assert_eq!(encoded(DtValue::Bin(vec![1; 70_000]))[..9], [0x1C, 0x70, 0x11, 0x01, 0, 0, 0, 0, 0]);
        assert_eq!(encoded(DtValue::List(vec![DtValue::Num(1)])), vec![0x40, 0x02, 0x20]);
    }

    #[test]
    fn roundtrips_scalar_types_through_the_token_stream() {
        let large_text = "я".repeat(70_000);
        let values = vec![
            DtValue::Num(0),
            DtValue::Num(9),
            DtValue::Num(10),
            DtValue::Num(255),
            DtValue::Num(256),
            DtValue::Num(65_535),
            DtValue::Num(65_536),
            DtValue::Num(u32::MAX as i64 + 1),
            DtValue::Num(i64::MAX),
            DtValue::Num(i64::MIN),
            DtValue::Num(-1),
            DtValue::Num(-255),
            DtValue::Num(-256),
            DtValue::Num(-65_535),
            DtValue::Num(-65_536),
            DtValue::Num(-(u32::MAX as i64)),
            DtValue::Num(-(u32::MAX as i64) - 1),
            DtValue::Str("Товары тест".into()),
            DtValue::Str("x".repeat(300)),
            DtValue::Str(large_text),
            DtValue::Str(String::new()),
            DtValue::Bin(vec![0, 1, 2, 0xff]),
            DtValue::Bin(vec![7u8; 300]),
            DtValue::Bin(vec![9u8; 70_000]),
            DtValue::Bin(Vec::new()),
            DtValue::Guid([0xab; 16]),
            DtValue::List(vec![
                DtValue::Num(1),
                DtValue::Str("вложенный".into()),
                DtValue::List(vec![DtValue::Bin(b"deep".to_vec()), DtValue::Guid([1; 16])]),
            ]),
        ];
        let value = DtValue::List(values);
        let mut writer = DtWriter::new();
        writer.write_value(&value);
        let dump = writer.finish();
        assert_eq!(&dump[..9], b"1CIBDmpF3");
        let parsed = DtReader::new(dump.as_slice())
            .unwrap()
            .read_all_values()
            .expect("read all values");
        assert_eq!(parsed, vec![value]);
    }

    #[test]
    fn roundtrips_folders_and_database_rows() {
        let schema = DtValue::List(vec![
            DtValue::Num(1),
            DtValue::List(vec![
                DtValue::Num(2),
                DtValue::List(vec![
                    DtValue::Str("Reference53".into()),
                    DtValue::Num(78),
                    DtValue::Num(53),
                    DtValue::Num(0),
                    DtValue::List(vec![DtValue::Num(0)]),
                    DtValue::List(vec![DtValue::Num(0)]),
                    DtValue::List(vec![DtValue::Num(0)]),
                    DtValue::Num(1),
                    DtValue::Num(82),
                ]),
                DtValue::List(vec![
                    DtValue::Str("Document56".into()),
                    DtValue::Num(78),
                    DtValue::Num(56),
                    DtValue::Num(0),
                    DtValue::List(vec![DtValue::Num(0)]),
                    DtValue::List(vec![DtValue::Num(0)]),
                    DtValue::List(vec![DtValue::Num(0)]),
                    DtValue::Num(1),
                    DtValue::Num(82),
                ]),
            ]),
        ]);
        let config_entries = vec![
            DtEntry {
                name: "root".into(),
                data: b"root-bytes".to_vec(),
            },
            DtEntry {
                name: "0002161a-1fb0-43bf-b737-cee25eedf8be".into(),
                data: Vec::new(),
            },
            DtEntry {
                name: "вложенный/файл.bin".into(),
                data: vec![0xde; 300],
            },
        ];
        let params_entries = vec![DtEntry {
            name: "DBNames".into(),
            data: b"not-a-config-row".to_vec(),
        }];
        let nested_entries = vec![DtEntry {
            name: "dir/sub/leaf.txt".into(),
            data: "текст".as_bytes().to_vec(),
        }];
        let ticks = 719_162 * 86_400 * 10_000;
        let wide_bin = vec![0xaa; 70_000];
        let table0: DtTable = vec![
            vec![
                None,
                Some(DtValue::Num(0)),
                Some(DtValue::Num(42)),
                Some(DtValue::Num(-7)),
                Some(DtValue::Str("Товары тест".into())),
                Some(DtValue::Str("я".repeat(300))),
                Some(DtValue::Str(String::new())),
                Some(DtValue::Bin(vec![1, 2, 3, 0xff])),
                Some(DtValue::Bin(vec![9; 300])),
                Some(DtValue::Bin(wide_bin.clone())),
                Some(DtValue::Bin(Vec::new())),
                Some(DtValue::Guid([0x5a; 16])),
                Some(DtValue::Num(1)),
                Some(DtValue::Num(0)),
                Some(DtValue::Num(ticks)),
                Some(DtValue::List(vec![
                    DtValue::Num(1),
                    DtValue::Str("вложенный".into()),
                ])),
            ],
            vec![Some(DtValue::Num(1)), Some(DtValue::Num(2))],
        ];
        let table1: DtTable = Vec::new();
        let table2: DtTable = vec![
            vec![Some(DtValue::Str("строка".into())), None],
            vec![None, Some(DtValue::Bin(b"\x00\x01".to_vec()))],
        ];

        let mut document = DtDocument::new();
        document.push_service("CompatibilityMode", &[DtValue::Num(80316)]);
        document.push_service(
            "CustomFlag",
            &[
                DtValue::Bin(b"IndexCompatibility".to_vec()),
                DtValue::Num(1),
            ],
        );
        document.set_folder("Config", config_entries.clone());
        document.set_folder("Params", params_entries.clone());
        document.set_folder("Nested/Folder", nested_entries.clone());
        document.set_database(
            schema.clone(),
            vec![table0.clone(), table1, table2.clone()],
        );
        let dump = document.to_bytes();
        assert_eq!(&dump[..9], b"1CIBDmpF3");

        let sections = DtReader::new(dump.as_slice())
            .unwrap()
            .read_folders_with_schema(&["Config", "Params", "Nested/Folder"])
            .expect("read sections");
        assert_eq!(sections.folders["Config"], config_entries);
        assert_eq!(sections.folders["Params"], params_entries);
        assert_eq!(sections.folders["Nested/Folder"], nested_entries);
        assert_eq!(sections.database_schema, Some(schema.clone()));

        let expected_rows = vec![table0.clone(), Vec::new(), table2.clone()];
        let mut seen: Vec<(usize, Vec<Option<DtValue>>)> = Vec::new();
        let names = DtReader::new(dump.as_slice())
            .unwrap()
            .read_database(|index, row| {
                seen.push((index, row));
                Ok(())
            })
            .expect("read database");
        assert_eq!(names, vec!["Reference53".to_string(), "Document56".to_string()]);
        let mut actual: Vec<DtTable> = vec![Vec::new(); expected_rows.len()];
        for (index, row) in seen {
            actual[index].push(row);
        }
        assert_eq!(actual, expected_rows);

        // Verify the raw top-level section shapes and row layout.
        let all = DtReader::new(dump.as_slice())
            .unwrap()
            .read_all_values()
            .expect("read all");
        assert_eq!(all.len(), 6);
        assert_eq!(
            all[0],
            DtValue::List(vec![
                DtValue::Bin(b"CompatibilityMode".to_vec()),
                DtValue::Num(80316)
            ])
        );
        assert_eq!(
            all[1],
            DtValue::List(vec![
                DtValue::Bin(b"CustomFlag".to_vec()),
                DtValue::Bin(b"IndexCompatibility".to_vec()),
                DtValue::Num(1)
            ])
        );
        let DtValue::List(folder_items) = &all[2] else {
            panic!("folder section must be a list");
        };
        assert_eq!(folder_items[0], DtValue::Bin(b"Folder".to_vec()));
        assert_eq!(folder_items[1], DtValue::Bin(b"Config".to_vec()));
        let DtValue::List(folder_body) = &folder_items[2] else {
            panic!("folder body must be a list");
        };
        assert_eq!(folder_body[0], DtValue::Num(0));
        let DtValue::List(row0) = &folder_body[1] else {
            panic!("folder row must be a list");
        };
        assert_eq!(row0[0], DtValue::Num(1));
        assert_eq!(row0[1], DtValue::Bin(b"root".to_vec()));
        assert_eq!(row0[2], DtValue::Num(1));
        assert_eq!(row0[3], DtValue::Num(0));
        assert_eq!(row0[9], DtValue::Num(b"root-bytes".len() as i64));
        assert_eq!(
            row0[11],
            DtValue::List(vec![
                DtValue::Num(0),
                DtValue::Bin(b"root-bytes".to_vec())
            ])
        );
        let DtValue::List(database_items) = &all[5] else {
            panic!("database section must be a list");
        };
        assert_eq!(database_items[0], DtValue::Bin(b"DataBase".to_vec()));
        let DtValue::List(container) = &database_items[1] else {
            panic!("database container must be a list");
        };
        assert_eq!(container[0], schema);
        // Binary scalar in table 0 row 0 field 7 is stored as `[0, chunk]`.
        let DtValue::List(table0_items) = &container[1] else {
            panic!("table 0 must be a list");
        };
        let DtValue::List(table0_row0) = &table0_items[1] else {
            panic!("table 0 row 0 must be a list");
        };
        // Field 0 is null (`0`), field 1 is `1, 0`, field 7 starts after 6+1 pairs.
        assert_eq!(table0_row0[0], DtValue::Num(0));
        assert_eq!(table0_row0[1], DtValue::Num(1));
        assert_eq!(table0_row0[2], DtValue::Num(0));
        assert_eq!(table0_row0[13], DtValue::Num(1));
        assert_eq!(
            table0_row0[14],
            DtValue::List(vec![
                DtValue::Num(0),
                DtValue::Bin(vec![1, 2, 3, 0xff])
            ])
        );
        assert_eq!(table0_row0[15], DtValue::Num(1));
        assert_eq!(
            table0_row0[16],
            DtValue::List(vec![DtValue::Num(0), DtValue::Bin(vec![9; 300])])
        );
    }

    #[test]
    fn roundtrips_empty_documents_and_replaces_folders() {
        let empty = DtDocument::new();
        let dump = empty.to_bytes();
        assert_eq!(&dump[..9], b"1CIBDmpF3");
        assert!(DtReader::new(dump.as_slice())
            .unwrap()
            .read_all_values()
            .unwrap()
            .is_empty());

        let mut document = DtDocument::new();
        document.set_folder(
            "Config",
            vec![DtEntry {
                name: "old".into(),
                data: vec![1],
            }],
        );
        document.set_folder(
            "Config",
            vec![DtEntry {
                name: "new".into(),
                data: vec![2, 3],
            }],
        );
        document.set_database(DtValue::List(vec![DtValue::Num(0), DtValue::List(vec![DtValue::Num(0)])]), Vec::new());
        assert_eq!(document.folders.len(), 1);
        let dump = document.to_bytes();
        assert_eq!(
            read_dt_folder(dump.as_slice(), "Config").unwrap(),
            vec![DtEntry {
                name: "new".into(),
                data: vec![2, 3]
            }]
        );
        let mut rows = 0usize;
        let names = DtReader::new(dump.as_slice())
            .unwrap()
            .read_database(|_, _| {
                rows += 1;
                Ok(())
            })
            .unwrap();
        assert!(names.is_empty());
        assert_eq!(rows, 0);

        // Writing to a file produces the same bytes as `to_bytes`.
        let path = std::env::temp_dir().join(format!(
            "remove1c-dt-writer-{}-{}.dt",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        document.write_file(&path).expect("write DT file");
        let bytes = std::fs::read(&path).expect("read DT file");
        let _ = std::fs::remove_file(&path);
        assert_eq!(bytes, dump);
    }

    #[test]
    fn converts_display_dates_back_to_dt_ticks() {
        assert_eq!(date_to_ticks("01.01.0001 00:00:00"), Some(0));
        assert_eq!(
            date_to_ticks("01.01.1970 00:00:00"),
            Some(719_162 * 86_400 * 10_000)
        );
        let ticks = (19_723 + 719_162) * 86_400 * 10_000 + (13 * 3600 + 45 * 60 + 30) * 10_000;
        assert_eq!(date_to_ticks("01.01.2024 13:45:30"), Some(ticks));
        assert_eq!(ticks_to_date(ticks), "01.01.2024 13:45:30");
        assert_eq!(
            date_to_ticks("15.12.2026 9:05:01").map(ticks_to_date),
            Some("15.12.2026 09:05:01".to_string())
        );
        assert_eq!(date_to_ticks("31.02.2024 00:00:00"), None);
        assert_eq!(date_to_ticks("01.13.2024 00:00:00"), None);
        assert_eq!(date_to_ticks("01.01.2024 24:00:00"), None);
        assert_eq!(date_to_ticks("not a date"), None);
        assert_eq!(date_to_ticks(""), None);
    }
}
