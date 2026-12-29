//! Reader for 1C:Enterprise file infobase `1Cv8.1CD`.
//!
//! Format notes (verified against the demo infobase copy, 8.3.8.0, 8192-byte pages):
//! * file header 24 bytes: `1CDBMSV8`, version 4 bytes, total pages u32 @12,
//!   page size u32 @20 (8.3.8.0 only);
//! * objects: signature `1C FD`, fat level u16 @2, length u64 @16, FAT entries u32
//!   from @24; fat level 0 lists data pages directly, fat level 1 lists FAT pages;
//! * root object page 2 stores table descriptions as 256-byte blob chains
//!   (`next:u32, size:i16, data[250]`); blob offset 1 starts the root directory
//!   (`locale[32]`, tables_count i32, offsets i32[]);
//! * table description lists fields `{"Name","Type",null,length,precision,"CS"|"CI"}`
//!   and `{"Files",data_page,blob_page,index_page}`. Row layout starts at offset 1,
//!   or 17 when an `RV` version field exists (its 16 bytes sit at offset 1..17);
//! * value encodings: `B` raw bytes, `VB` u16 byte count + raw bytes
//!   (variable-length binary, max length from the description), `L` 1 byte
//!   bool, `N` packed BCD nibbles (first nibble sign: 0 = negative, 1 =
//!   positive), `NVC` u16 char count + UTF-16LE, `NC` fixed UTF-16LE, `DT` 7
//!   bytes BCD `YYYYMMDDHHMMSS`, `RV` four i32 numbers, `NT`/`I` 8-byte blob
//!   reference (offset,size) into the table blob object;
//! * optional NULL prefix byte for fields with the null flag (0 = NULL).

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::fs::File;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cd1Error {
    Io(String),
    BadSignature(Vec<u8>),
    UnsupportedVersion(String),
    Truncated,
    BadTableDescription(String),
    BadValue(String),
}

impl fmt::Display for Cd1Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Cd1Error::Io(s) => write!(f, "io error: {}", s),
            Cd1Error::BadSignature(s) => write!(f, "not a 1CD object (signature {:02X?})", s),
            Cd1Error::UnsupportedVersion(v) => write!(f, "unsupported 1CD format version {}", v),
            Cd1Error::Truncated => write!(f, "unexpected end of file"),
            Cd1Error::BadTableDescription(s) => write!(f, "bad table description: {}", s),
            Cd1Error::BadValue(s) => write!(f, "bad value: {}", s),
        }
    }
}

impl std::error::Error for Cd1Error {}

pub type Result<T> = std::result::Result<T, Cd1Error>;

const PAGE_HEADER_SIZE: usize = 24;
const ROOT_OBJECT_PAGE: usize = 2;
const BLOB_CHUNK: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl fmt::Display for DateTime {
    /// 1C display form: `DD.MM.YYYY H:MM:SS` (hour without leading zero).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:02}.{:02}.{:04} {:02}:{:02}:{:02}",
            self.day, self.month, self.year, self.hour, self.minute, self.second
        )
    }
}

/// BLOB reference stored inline in `NT`/`I` fields (8 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cd1BlobRef {
    /// Chunk offset in the table's blob object (units of 256 bytes).
    pub chunk: u32,
    /// Byte size of the blob.
    pub size: u32,
    /// True for `NT` (UTF-16LE text), false for `I` (binary).
    pub text: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Cd1Value {
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
    Binary(Vec<u8>),
    DateTime(DateTime),
    Version(String),
    Blob(Cd1BlobRef),
}

impl Cd1Value {
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Cd1Value::Text(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_number(&self) -> Option<f64> {
        match self {
            Cd1Value::Number(n) => Some(*n),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Cd1Value::Bool(b) => Some(*b),
            _ => None,
        }
    }
    /// Hex string of binary data (used for `_IDRREF` style values).
    pub fn hex(&self) -> Option<String> {
        match self {
            Cd1Value::Binary(b) => Some(b.iter().map(|x| format!("{:02X}", x)).collect()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldType {
    Binary,
    Bool,
    Numeric,
    TextFixed,
    TextVar,
    Version,
    Number64,
    Integer64,
    DateTime,
}

/// Schema of one field for [`Cd1Writer::create_table_with_schema`].
///
/// The field carries everything the table description needs: the physical
/// column name, the 1CD type code and its length/precision. `null_exists`
/// adds the one-byte NULL prefix used by many real 1C fields; the row layout is
/// computed from the same rules as when reading an existing table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldSpec {
    pub name: String,
    pub ftype: FieldType,
    pub length: u32,
    pub precision: u32,
    pub null_exists: bool,
    pub case_sensitive: bool,
}

impl FieldSpec {
    pub fn new(name: impl Into<String>, ftype: FieldType, length: u32, precision: u32) -> FieldSpec {
        FieldSpec {
            name: name.into(),
            ftype,
            length,
            precision,
            null_exists: false,
            case_sensitive: true,
        }
    }

    /// Add (or remove) the NULL prefix byte of the field.
    pub fn nullable(mut self, null_exists: bool) -> FieldSpec {
        self.null_exists = null_exists;
        self
    }

    /// Mark the field as case-insensitive (`CI` in the table description).
    pub fn case_insensitive(mut self) -> FieldSpec {
        self.case_sensitive = false;
        self
    }

    fn type_code(&self) -> &'static str {
        match self.ftype {
            FieldType::Binary => "B",
            FieldType::Bool => "L",
            FieldType::Numeric => "N",
            FieldType::TextFixed => "NC",
            FieldType::TextVar => "NVC",
            FieldType::Version => "RV",
            FieldType::Number64 => "NT",
            FieldType::Integer64 => "I",
            FieldType::DateTime => "DT",
        }
    }
}

/// Default schema of [`Cd1Writer::create_table`].
fn default_field_specs() -> Vec<FieldSpec> {
    vec![
        FieldSpec::new("_IDRREF", FieldType::Binary, 16, 0),
        FieldSpec::new("_MARKED", FieldType::Bool, 0, 0),
        FieldSpec::new("_VALUE", FieldType::TextVar, 100, 0).case_insensitive(),
    ]
}

fn validate_field_specs(fields: &[FieldSpec]) -> Result<()> {
    for (i, field) in fields.iter().enumerate() {
        if field.name.is_empty() {
            return Err(Cd1Error::BadValue(format!("field {} has an empty name", i)));
        }
        if field.name.chars().any(|c| c == '"' || c.is_control()) {
            return Err(Cd1Error::BadValue(format!(
                "field name {:?} contains a quote or control character",
                field.name
            )));
        }
        if fields[..i]
            .iter()
            .any(|other| other.name.eq_ignore_ascii_case(&field.name))
        {
            return Err(Cd1Error::BadValue(format!(
                "duplicate field name {:?}",
                field.name
            )));
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct Cd1Field {
    pub name: String,
    pub ftype: FieldType,
    pub null_exists: bool,
    pub length: u32,
    pub precision: u32,
    pub case_sensitive: bool,
    /// Byte offset inside a row (including the optional null prefix byte).
    pub data_offset: usize,
    /// Total bytes occupied by the field in a row.
    pub data_length: usize,
}

impl Cd1Field {
    /// True for a `VB` (variable-length binary) field.
    ///
    /// `VB` keeps [`FieldType::Binary`] as its value kind (so the enum stays
    /// compatible with the rest of the project) but occupies a two-byte-longer
    /// row slot: a little-endian `u16` byte count followed by the data. A fixed
    /// `B(n)` field occupies exactly `n` bytes, so the slot size is what tells
    /// the two apart: `n + 2` for `VB(n)` (plus the NULL byte when present).
    pub fn is_variable_binary(&self) -> bool {
        self.ftype == FieldType::Binary
            && self.data_length == self.length as usize + 2 + self.null_exists as usize
    }
}

#[derive(Debug, Clone)]
pub struct Cd1Table {
    pub name: String,
    pub fields: Vec<Cd1Field>,
    pub data_page: u32,
    pub blob_page: u32,
    pub index_page: u32,
    pub row_length: usize,
}

impl Cd1Table {
    pub fn field(&self, name: &str) -> Option<&Cd1Field> {
        self.fields.iter().find(|f| f.name == name)
    }

    /// Build the in-memory description of a table with the given schema but no
    /// file pages. Useful to plan or map a table before it is created.
    pub fn from_schema(name: &str, fields: &[FieldSpec]) -> Result<Cd1Table> {
        validate_field_specs(fields)?;
        Cd1Table::parse(&table_description(name, 0, 0, fields))
    }

    fn parse(desc: &str) -> Result<Cd1Table> {
        let name_start = desc
            .find('"')
            .ok_or_else(|| Cd1Error::BadTableDescription("no name".into()))?;
        let name_end = desc[name_start + 1..]
            .find('"')
            .map(|i| name_start + 1 + i)
            .ok_or_else(|| Cd1Error::BadTableDescription("unterminated name".into()))?;
        let name = desc[name_start + 1..name_end].to_string();

        let fields_marker = desc
            .find("{\"Fields\"")
            .ok_or_else(|| Cd1Error::BadTableDescription(format!("{}: no Fields", name)))?;
        let fields_start = desc[fields_marker..]
            .find(',')
            .map(|i| fields_marker + i + 1)
            .ok_or_else(|| Cd1Error::BadTableDescription("fields comma".into()))?;
        let indexes_at = desc[fields_start..]
            .find("{\"Indexes\"")
            .map(|i| fields_start + i)
            .ok_or_else(|| Cd1Error::BadTableDescription(format!("{}: no Indexes", name)))?;
        let mut fields_block = &desc[fields_start..indexes_at];
        // Trim the closing "}," of the Fields array if present.
        fields_block = fields_block.trim();
        if let Some(stripped) = fields_block.strip_suffix("},") {
            fields_block = stripped;
        } else if let Some(stripped) = fields_block.strip_suffix('}') {
            fields_block = stripped;
        }

        let has_rv = fields_block
            .lines()
            .any(|l| l.contains("\"RV\""));
        let mut offset: usize = if has_rv { 17 } else { 1 };

        let mut fields = Vec::new();
        for line in fields_block.lines() {
            let line = line.trim();
            if !line.starts_with('{') {
                continue;
            }
            let (fname, ftype_code, null_flag, length, precision, cs) = parse_field_line(line)
                .ok_or_else(|| {
                    Cd1Error::BadTableDescription(format!("{}: bad field line {}", name, line))
                })?;
            let (ftype, base_size) = match ftype_code.as_str() {
                "B" => (FieldType::Binary, field_base_size(FieldType::Binary, length)?),
                // VB(n): u16 length prefix + up to n data bytes.
                "VB" => (FieldType::Binary, length as usize + 2),
                "L" => (FieldType::Bool, field_base_size(FieldType::Bool, length)?),
                "N" => (FieldType::Numeric, field_base_size(FieldType::Numeric, length)?),
                "NC" => (FieldType::TextFixed, field_base_size(FieldType::TextFixed, length)?),
                "NVC" => (FieldType::TextVar, field_base_size(FieldType::TextVar, length)?),
                "RV" => (FieldType::Version, field_base_size(FieldType::Version, length)?),
                "NT" => (FieldType::Number64, field_base_size(FieldType::Number64, length)?),
                "I" => (FieldType::Integer64, field_base_size(FieldType::Integer64, length)?),
                "DT" => (FieldType::DateTime, field_base_size(FieldType::DateTime, length)?),
                other => {
                    return Err(Cd1Error::BadTableDescription(format!(
                        "{}: unknown field type {}",
                        name, other
                    )))
                }
            };
            let data_length = if null_flag { 1 + base_size } else { base_size };
            let data_offset = if ftype == FieldType::Version {
                1
            } else {
                let off = offset;
                offset += data_length;
                off
            };
            fields.push(Cd1Field {
                name: fname,
                ftype,
                null_exists: null_flag,
                length,
                precision,
                case_sensitive: cs,
                data_offset,
                data_length,
            });
        }

        let files_marker = desc
            .find("{\"Files\"")
            .ok_or_else(|| Cd1Error::BadTableDescription(format!("{}: no Files", name)))?;
        let after = &desc[files_marker + "{\"Files\"".len()..];
        let close = after
            .find('}')
            .ok_or_else(|| Cd1Error::BadTableDescription("files close".into()))?;
        let nums: Vec<u32> = after[..close]
            .split(',')
            .filter_map(|s| s.trim().parse::<u32>().ok())
            .collect();
        if nums.len() < 3 {
            return Err(Cd1Error::BadTableDescription(format!(
                "{}: bad Files entry",
                name
            )));
        }

        Ok(Cd1Table {
            name,
            fields,
            data_page: nums[0],
            blob_page: nums[1],
            index_page: nums[2],
            row_length: offset.max(5),
        })
    }
}

fn field_base_size(ftype: FieldType, length: u32) -> Result<usize> {
    let n = match ftype {
        FieldType::Binary => length as usize,
        FieldType::Bool => 1,
        FieldType::Numeric => (length as usize) / 2 + 1,
        FieldType::TextFixed => length as usize * 2,
        FieldType::TextVar => length as usize * 2 + 2,
        FieldType::Version => 16,
        FieldType::Number64 | FieldType::Integer64 => 8,
        FieldType::DateTime => 7,
    };
    Ok(n)
}

/// Parse one field line `{"NAME","TYPE",null,length,precision,"CS"}`.
fn parse_field_line(line: &str) -> Option<(String, String, bool, u32, u32, bool)> {
    let toks: Vec<String> = line
        .trim()
        .trim_start_matches('{')
        .trim_end_matches(|c| c == '}' || c == ',')
        .split(',')
        .map(|t| t.trim().trim_matches('"').to_string())
        .collect();
    if toks.len() < 6 {
        return None;
    }
    Some((
        toks[0].clone(),
        toks[1].clone(),
        toks[2] == "1",
        toks[3].parse().ok()?,
        toks[4].parse().ok()?,
        toks[5] == "CS",
    ))
}

#[derive(Debug, Clone)]
pub struct Cd1Row {
    pub bytes: Vec<u8>,
}

impl Cd1Row {
    pub fn is_empty(&self) -> bool {
        self.bytes.first().copied() == Some(1)
    }
}

/// Environment override for the default page cache budget (MiB). When unset
/// (or invalid/empty), [`Cd1File::open`] / [`Cd1File::from_bytes`] use
/// `core::storage::effective_page_cache_bytes()` (storage INI/settings,
/// default 64 MiB).
const PAGE_CACHE_ENV: &str = "REMOVE1C_PAGE_CACHE_MB";

/// Read exactly `buf.len()` bytes at `offset` without changing the file's
/// current seek position (positional reads via `OVERLAPPED` on Windows /
/// `pread` on Unix).
#[cfg(windows)]
fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        match file.seek_read(buf, offset) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "short read",
                ))
            }
            Ok(n) => {
                offset += n as u64;
                buf = &mut buf[n..];
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(unix)]
fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    while !buf.is_empty() {
        match file.read_at(buf, offset) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "short read",
                ))
            }
            Ok(n) => {
                offset += n as u64;
                buf = &mut buf[n..];
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(not(any(windows, unix)))]
fn read_exact_at(_file: &File, _buf: &mut [u8], _offset: u64) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "positional file reads are not supported on this platform",
    ))
}

enum Backend {
    File { file: File, len: u64 },
    Memory(Vec<u8>),
}

impl Backend {
    fn len(&self) -> u64 {
        match self {
            Backend::File { len, .. } => *len,
            Backend::Memory(data) => data.len() as u64,
        }
    }
}

struct CacheEntry {
    page: Arc<Vec<u8>>,
    tick: u64,
}

/// Bounded page cache with exact LRU eviction (page number -> page bytes).
struct PageCache {
    map: HashMap<u32, CacheEntry>,
    order: BTreeMap<u64, u32>,
    tick: u64,
    bytes: usize,
    capacity: usize,
}

impl PageCache {
    fn new(capacity: usize) -> PageCache {
        PageCache {
            map: HashMap::new(),
            order: BTreeMap::new(),
            tick: 0,
            bytes: 0,
            capacity,
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.tick += 1;
        self.tick
    }

    fn get(&mut self, page: u32) -> Option<Arc<Vec<u8>>> {
        let old_tick = self.map.get(&page)?.tick;
        self.order.remove(&old_tick);
        let tick = self.next_tick();
        let entry = self.map.get_mut(&page)?;
        entry.tick = tick;
        let data = entry.page.clone();
        self.order.insert(tick, page);
        Some(data)
    }

    fn insert(&mut self, page: u32, data: Arc<Vec<u8>>) {
        if let Some(old) = self.map.remove(&page) {
            self.order.remove(&old.tick);
            self.bytes = self.bytes.saturating_sub(old.page.len());
        }
        let tick = self.next_tick();
        self.bytes += data.len();
        self.map.insert(
            page,
            CacheEntry {
                page: data,
                tick,
            },
        );
        self.order.insert(tick, page);
        while self.bytes > self.capacity && self.map.len() > 1 {
            let Some((&oldest_tick, &oldest_page)) = self.order.iter().next() else {
                break;
            };
            self.order.remove(&oldest_tick);
            if let Some(old) = self.map.remove(&oldest_page) {
                self.bytes = self.bytes.saturating_sub(old.page.len());
            }
        }
    }

    fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
        self.bytes = 0;
    }
}

/// Page list and byte length of one object stored in the 1CD file.
struct ObjectIndex {
    fat_level: u16,
    length: usize,
    pages: Vec<u32>,
}

/// Parse an explicit `REMOVE1C_PAGE_CACHE_MB` value: MiB with an optional
/// `m`/`mb` suffix (`64`, `64m`, `64MB`). Empty/invalid values return `None`
/// so callers fall back to the storage settings.
fn parse_page_cache_env(value: &str) -> Option<usize> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let number = lower
        .strip_suffix("mb")
        .or_else(|| lower.strip_suffix('m'))
        .unwrap_or(lower.as_str())
        .trim();
    let mb = number.parse::<u64>().ok()?;
    Some(usize::try_from(mb.saturating_mul(1024 * 1024)).unwrap_or(usize::MAX))
}

/// Default page-cache capacity for new readers, clamped to at least one page.
///
/// Precedence: explicit `REMOVE1C_PAGE_CACHE_MB` environment variable (kept
/// for backwards compatibility and for changing the budget after the global
/// settings were loaded), then the process storage settings
/// (`StorageSettings::resolved_page_cache_bytes()`: configured `page_cache_mb`
/// clamped by the `disk` mode cap and any memory limit; `0` disables the cache
/// leaving one page). An explicit env value is clamped by the same mode/limit
/// rules.
fn page_cache_capacity_bytes(
    settings: &crate::core::storage::StorageSettings,
    page_size: u32,
) -> usize {
    let requested = std::env::var(PAGE_CACHE_ENV)
        .ok()
        .and_then(|v| parse_page_cache_env(&v))
        .map(|bytes| settings.clamp_page_cache_bytes(bytes as u64))
        .unwrap_or_else(|| settings.resolved_page_cache_bytes());
    let requested = usize::try_from(requested).unwrap_or(usize::MAX);
    requested.max(page_size as usize)
}

fn pressure_limits_for(
    settings: &crate::core::storage::StorageSettings,
) -> Option<(u64, u64)> {
    let limits = (
        settings.memory_limit_bytes(),
        settings.memory_hard_limit_bytes(),
    );
    if limits.0 > 0 || limits.1 > 0 {
        Some(limits)
    } else {
        None
    }
}

/// File-backed reader for `1Cv8.1CD`.
///
/// The file is never loaded into memory as a whole: pages are fetched on
/// demand with positional reads and kept in a bounded LRU page cache
/// (budget from storage settings `resolved_page_cache_bytes` /
/// `REMOVE1C_PAGE_CACHE_MB`, default 64 MiB), and object page lists are cached
/// once per object. With configured memory limits the reader also reacts to
/// pressure: on soft/hard limit misses the page cache is cleared and only the
/// current page is kept. [`Cd1File::open_with_cache_bytes`] /
/// [`Cd1File::from_bytes_with_cache_bytes`] take an explicit budget that
/// always wins and do not react to memory pressure. [`Cd1File::from_bytes`]
/// keeps the same API for in-memory images (tests, freshly written buffers)
/// over the same cache.
pub struct Cd1File {
    backend: Backend,
    cache: Mutex<PageCache>,
    object_index: Mutex<HashMap<u32, Arc<ObjectIndex>>>,
    pressure_limits: Option<(u64, u64)>,
    pub version: [u8; 4],
    pub total_pages: u32,
    pub page_size: u32,
    pub locale: String,
    pub tables: Vec<Cd1Table>,
    root_obj: Vec<u8>,
}

impl Cd1File {
    pub fn open(path: &std::path::Path) -> Result<Cd1File> {
        let file = File::open(path).map_err(|e| Cd1Error::Io(e.to_string()))?;
        let len = file
            .metadata()
            .map_err(|e| Cd1Error::Io(e.to_string()))?
            .len();
        let mut header = [0u8; PAGE_HEADER_SIZE];
        read_exact_at(&file, &mut header, 0).map_err(|e| Cd1Error::Io(e.to_string()))?;
        let (_version, _total_pages, page_size) = parse_header(&header, len)?;
        let settings = crate::core::storage::storage_settings();
        let cache_bytes = page_cache_capacity_bytes(&settings, page_size);
        Cd1File::from_backend(
            Backend::File { file, len },
            cache_bytes,
            pressure_limits_for(&settings),
        )
    }

    /// Open with an explicit page cache budget (for tests / embedded tuning).
    /// Explicit readers do not react to memory-limit pressure.
    pub fn open_with_cache_bytes(path: &std::path::Path, cache_bytes: usize) -> Result<Cd1File> {
        let file = File::open(path).map_err(|e| Cd1Error::Io(e.to_string()))?;
        let len = file
            .metadata()
            .map_err(|e| Cd1Error::Io(e.to_string()))?
            .len();
        Cd1File::from_backend(Backend::File { file, len }, cache_bytes, None)
    }

    pub fn from_bytes(data: Vec<u8>) -> Result<Cd1File> {
        let page_size = parse_header_page_size(&data)?;
        let settings = crate::core::storage::storage_settings();
        let cache_bytes = page_cache_capacity_bytes(&settings, page_size);
        Cd1File::from_backend(
            Backend::Memory(data),
            cache_bytes,
            pressure_limits_for(&settings),
        )
    }

    /// In-memory image with an explicit page cache budget (for tests).
    pub fn from_bytes_with_cache_bytes(data: Vec<u8>, cache_bytes: usize) -> Result<Cd1File> {
        Cd1File::from_backend(Backend::Memory(data), cache_bytes, None)
    }

    fn from_backend(
        backend: Backend,
        cache_bytes: usize,
        pressure_limits: Option<(u64, u64)>,
    ) -> Result<Cd1File> {
        let mut header = [0u8; PAGE_HEADER_SIZE];
        read_backend_at(&backend, 0, &mut header)?;
        let (version, total_pages, page_size) = parse_header(&header, backend.len())?;
        let cache_bytes = cache_bytes.max(page_size as usize);
        let mut file = Cd1File {
            backend,
            cache: Mutex::new(PageCache::new(cache_bytes)),
            object_index: Mutex::new(HashMap::new()),
            pressure_limits,
            version,
            total_pages,
            page_size,
            locale: String::new(),
            tables: Vec::new(),
            root_obj: Vec::new(),
        };
        file.read_root()?;
        Ok(file)
    }

    pub fn version_string(&self) -> String {
        format!(
            "{}.{}.{}.{}",
            self.version[0], self.version[1], self.version[2], self.version[3]
        )
    }

    /// Page cache budget in bytes.
    pub fn cache_capacity_bytes(&self) -> usize {
        self.lock_cache().capacity
    }

    /// Number of pages currently held in the cache.
    pub fn cached_pages(&self) -> usize {
        self.lock_cache().map.len()
    }

    /// Bytes currently held in the cache.
    pub fn cached_bytes(&self) -> usize {
        self.lock_cache().bytes
    }

    /// Drop all cached pages (object page lists stay cached).
    pub fn clear_page_cache(&self) {
        self.lock_cache().clear();
    }

    fn pressure_now(&self) -> crate::core::storage::MemoryPressure {
        use crate::core::storage::MemoryPressure;
        let Some((soft, hard)) = self.pressure_limits else {
            return MemoryPressure::Ok;
        };
        let rss = crate::core::mem::current_rss_bytes();
        if hard > 0 && rss >= hard {
            MemoryPressure::HardLimit
        } else if soft > 0 && rss >= soft {
            MemoryPressure::SoftLimit
        } else {
            MemoryPressure::Ok
        }
    }

    /// Memory pressure for this reader's captured limits (always `Ok` for
    /// explicit-budget readers).
    pub fn memory_pressure(&self) -> crate::core::storage::MemoryPressure {
        self.pressure_now()
    }

    /// Clear the page cache if configured memory limits are currently
    /// exceeded; returns `true` when pages were dropped. On subsequent misses
    /// the cache only retains one page while pressure persists.
    pub fn apply_memory_pressure(&self) -> bool {
        if self.pressure_now() == crate::core::storage::MemoryPressure::Ok {
            return false;
        }
        let mut cache = self.lock_cache();
        if cache.map.is_empty() {
            false
        } else {
            cache.clear();
            true
        }
    }

    fn lock_cache(&self) -> std::sync::MutexGuard<'_, PageCache> {
        self.cache.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Fetch one page (cached, or read from the backend on demand).
    fn read_page(&self, n: u32) -> Result<Arc<Vec<u8>>> {
        let ps = self.page_size as u64;
        let start = (n as u64)
            .checked_mul(ps)
            .ok_or(Cd1Error::Truncated)?;
        let end = start.checked_add(ps).ok_or(Cd1Error::Truncated)?;
        if end > self.backend.len() {
            return Err(Cd1Error::Truncated);
        }
        let mut cache = self.lock_cache();
        if let Some(page) = cache.get(n) {
            return Ok(page);
        }
        let mut data = vec![0u8; self.page_size as usize];
        read_backend_at(&self.backend, start, &mut data)?;
        let data = Arc::new(data);
        // Under soft/hard memory pressure drop cached pages on each miss so
        // the reader keeps at most the page currently being used.
        if self.pressure_now() != crate::core::storage::MemoryPressure::Ok {
            cache.clear();
        }
        cache.insert(n, data.clone());
        Ok(data)
    }

    /// Raw right-hand side for [`Cd1Writer::new`].
    fn all_bytes(&self) -> Vec<u8> {
        match &self.backend {
            Backend::Memory(data) => data.clone(),
            Backend::File { file, len } => {
                let mut out = vec![0u8; *len as usize];
                read_exact_at(file, &mut out, 0)
                    .expect("Cd1File: re-reading backing file for writer failed");
                out
            }
        }
    }

    /// Page list + declared byte length of the object at `page_num`.
    fn object_index(&self, page_num: u32) -> Result<Arc<ObjectIndex>> {
        {
            let map = self
                .object_index
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if let Some(idx) = map.get(&page_num) {
                return Ok(idx.clone());
            }
        }
        let header = self.read_page(page_num)?;
        if header.len() < PAGE_HEADER_SIZE || header[0] != 0x1C || header[1] != 0xFD {
            return Err(Cd1Error::BadSignature(
                header[..2.min(header.len())].to_vec(),
            ));
        }
        let fat_level = u16::from_le_bytes([header[2], header[3]]);
        let length = u64::from_le_bytes([
            header[16], header[17], header[18], header[19], header[20], header[21], header[22],
            header[23],
        ]) as usize;
        let page_size = self.page_size as usize;
        let n_entries = (page_size - PAGE_HEADER_SIZE) / 4;
        let mut fat = Vec::with_capacity(n_entries);
        for i in 0..n_entries {
            let o = PAGE_HEADER_SIZE + i * 4;
            fat.push(u32::from_le_bytes([
                header[o],
                header[o + 1],
                header[o + 2],
                header[o + 3],
            ]));
        }
        let mut pages: Vec<u32> = Vec::new();
        match fat_level {
            0 => {
                let need = (length + page_size - 1) / page_size;
                pages.extend(fat.iter().take(need).copied());
            }
            1 => {
                for ip in fat {
                    if ip == 0 {
                        break;
                    }
                    let buf = self.read_page(ip)?;
                    for chunk in buf.chunks_exact(4) {
                        let v = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                        if v == 0 {
                            break;
                        }
                        pages.push(v);
                    }
                }
            }
            other => {
                return Err(Cd1Error::BadValue(format!(
                    "unsupported fat level {}",
                    other
                )))
            }
        }
        let idx = Arc::new(ObjectIndex {
            fat_level,
            length,
            pages,
        });
        let mut map = self
            .object_index
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        Ok(map.entry(page_num).or_insert_with(|| idx.clone()).clone())
    }

    /// FAT level (0 = direct page list, 1 = indirect FAT pages) of the object
    /// whose header lives at `page_num`.
    pub fn object_fat_level(&self, page_num: u32) -> Result<u16> {
        Ok(self.object_index(page_num)?.fat_level)
    }

    /// Read a database object whose pages are described by the header at `page`.
    pub fn read_object(&self, page_num: u32) -> Result<Vec<u8>> {
        let idx = self.object_index(page_num)?;
        let ps = self.page_size as usize;
        let available = idx.pages.len().saturating_mul(ps).min(idx.length);
        let mut out = Vec::with_capacity(available);
        for &p in &idx.pages {
            if out.len() >= available {
                break;
            }
            let page = self.read_page(p)?;
            let take = ps.min(available - out.len());
            out.extend_from_slice(&page[..take]);
        }
        out.truncate(available);
        Ok(out)
    }

    fn read_root_blob(&self, offset: usize) -> Result<Vec<u8>> {
        read_blob_chain(&self.root_obj, offset)
    }

    fn read_root(&mut self) -> Result<()> {
        let root = self.read_object(ROOT_OBJECT_PAGE as u32)?;
        self.root_obj = root;
        let dir = self.read_root_blob(1)?;
        if dir.len() < 36 {
            return Err(Cd1Error::Truncated);
        }
        let locale_raw = &dir[0..32];
        let locale_end = locale_raw.iter().position(|&b| b == 0).unwrap_or(32);
        self.locale = String::from_utf8_lossy(&locale_raw[..locale_end]).into_owned();
        let count = i32::from_le_bytes([dir[32], dir[33], dir[34], dir[35]]);
        if count < 0 || count as usize > 100_000 {
            return Err(Cd1Error::BadValue(format!("bad table count {}", count)));
        }
        let count = count as usize;
        if dir.len() < 36 + count * 4 {
            return Err(Cd1Error::Truncated);
        }
        let mut offsets = Vec::with_capacity(count);
        for i in 0..count {
            let o = 36 + i * 4;
            offsets.push(i32::from_le_bytes([dir[o], dir[o + 1], dir[o + 2], dir[o + 3]]) as usize);
        }
        for off in offsets {
            let text = self.read_root_blob(off)?;
            let text = String::from_utf8_lossy(&text).into_owned();
            self.tables.push(Cd1Table::parse(&text)?);
        }
        Ok(())
    }

    pub fn table(&self, name: &str) -> Option<&Cd1Table> {
        self.tables.iter().find(|t| t.name.eq_ignore_ascii_case(name))
    }

    /// Visit every row (including empty slots) of a table's data object
    /// without materializing the whole table object. The same row buffer is
    /// reused between calls; clone `row.bytes` if it must outlive the callback.
    pub fn visit_rows<F>(&self, table: &Cd1Table, mut f: F) -> Result<()>
    where
        F: FnMut(&Cd1Row) -> Result<()>,
    {
        let rl = table.row_length;
        if rl == 0 {
            return Ok(());
        }
        let idx = self.object_index(table.data_page)?;
        let ps = self.page_size as usize;
        let mut remaining = idx.length;
        if let Some(max) = idx.pages.len().checked_mul(ps) {
            remaining = remaining.min(max);
        }
        let mut row = Cd1Row {
            bytes: vec![0u8; rl],
        };
        let mut filled = 0usize;
        for &p in &idx.pages {
            if remaining == 0 {
                break;
            }
            let page = self.read_page(p)?;
            let take = ps.min(remaining);
            let mut off = 0usize;
            while off < take {
                let n = (rl - filled).min(take - off);
                row.bytes[filled..filled + n].copy_from_slice(&page[off..off + n]);
                filled += n;
                off += n;
                if filled == rl {
                    f(&row)?;
                    filled = 0;
                }
            }
            remaining -= take;
        }
        Ok(())
    }

    /// Number of `row_length` rows in a table's data object (including empty
    /// slots), computed from the object header without reading row data.
    pub fn row_count(&self, table: &Cd1Table) -> Result<usize> {
        let rl = table.row_length;
        if rl == 0 {
            return Ok(0);
        }
        let idx = self.object_index(table.data_page)?;
        let ps = self.page_size as usize;
        let mut len = idx.length;
        if let Some(max) = idx.pages.len().checked_mul(ps) {
            len = len.min(max);
        }
        Ok(len / rl)
    }

    /// All rows of a table's data object (including empty slots).
    ///
    /// Kept API-compatible for callers that need owned rows; read-only paths
    /// should prefer [`Cd1File::visit_rows`] to avoid holding a copy of the
    /// whole table in memory.
    pub fn table_rows(&self, table: &Cd1Table) -> Result<Vec<Cd1Row>> {
        let mut rows = Vec::new();
        self.visit_rows(table, |row| {
            rows.push(row.clone());
            Ok(())
        })?;
        Ok(rows)
    }

    /// Decode a single field of a row.
    pub fn value(&self, table: &Cd1Table, row: &Cd1Row, field_name: &str) -> Result<Cd1Value> {
        let field = table
            .field(field_name)
            .ok_or_else(|| Cd1Error::BadValue(format!("no field {}", field_name)))?;
        if row.is_empty() {
            return Ok(Cd1Value::Null);
        }
        let start = field.data_offset;
        let end = start + field.data_length;
        if end > row.bytes.len() {
            return Err(Cd1Error::Truncated);
        }
        let mut buf = &row.bytes[start..end];
        if field.null_exists {
            if buf.is_empty() {
                return Err(Cd1Error::Truncated);
            }
            if buf[0] == 0 {
                return Ok(Cd1Value::Null);
            }
            buf = &buf[1..];
        }
        decode_field(field, buf)
    }

    /// Decode all fields of a row (in field order).
    pub fn row_values(&self, table: &Cd1Table, row: &Cd1Row) -> Result<Vec<(String, Cd1Value)>> {
        let mut out = Vec::with_capacity(table.fields.len());
        for f in &table.fields {
            out.push((f.name.clone(), self.value(table, row, &f.name)?));
        }
        Ok(out)
    }

    /// Stream the payload of a blob (256-byte chunk chain) from a table's blob
    /// object through the page cache, calling `f` for each contiguous chunk
    /// piece without materializing the whole blob. Returns the bytes emitted
    /// (at most `size`).
    ///
    /// The object page list is cached by header page, so resolving many blobs
    /// of the same table does not rebuild it (the accounting base's `CONFIG`
    /// blob object is ~557 MB with a level-1 FAT).
    pub fn visit_blob_chunks<F>(
        &self,
        blob_page: u32,
        chunk_offset: u32,
        size: u32,
        mut f: F,
    ) -> Result<u64>
    where
        F: FnMut(&[u8]) -> Result<()>,
    {
        if size == 0 {
            return Ok(0);
        }
        let idx = self.object_index(blob_page)?;
        let length = idx.length;
        let page_size = self.page_size as usize;
        let mut written = 0u64;
        let target = size as u64;
        let mut pos = chunk_offset as usize;
        for _ in 0..1_000_000 {
            let start = pos.checked_mul(BLOB_CHUNK).ok_or(Cd1Error::Truncated)?;
            if start + BLOB_CHUNK > length {
                return Err(Cd1Error::Truncated);
            }
            let page_index = start / page_size;
            let within = start % page_size;
            if within + BLOB_CHUNK > page_size {
                return Err(Cd1Error::Truncated);
            }
            let page_num = *idx.pages.get(page_index).ok_or(Cd1Error::Truncated)?;
            let page = self.read_page(page_num)?;
            let block = &page[within..within + BLOB_CHUNK];
            let next = u32::from_le_bytes([block[0], block[1], block[2], block[3]]);
            let chunk_size = i16::from_le_bytes([block[4], block[5]]);
            if chunk_size < 0 {
                return Err(Cd1Error::BadValue("negative blob size".into()));
            }
            let chunk_size = chunk_size as usize;
            if 6 + chunk_size > block.len() {
                return Err(Cd1Error::Truncated);
            }
            let remaining = (target - written) as usize;
            let take = chunk_size.min(remaining);
            if take > 0 {
                f(&block[6..6 + take])?;
                written += take as u64;
            }
            if written >= target || next == 0 {
                break;
            }
            pos = next as usize;
        }
        Ok(written)
    }

    /// Read a blob (256-byte chunk chain) from a table's blob object.
    ///
    /// The blob object is addressed page by page through the page cache and
    /// its page list is cached per object; the payload is accumulated into
    /// the returned buffer (use [`Cd1File::visit_blob_chunks`] to stream).
    pub fn read_blob_data(&self, blob_page: u32, chunk_offset: u32, size: u32) -> Result<Vec<u8>> {
        if size == 0 {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(size as usize);
        self.visit_blob_chunks(blob_page, chunk_offset, size, |chunk| {
            out.extend_from_slice(chunk);
            Ok(())
        })?;
        out.truncate(size as usize);
        Ok(out)
    }

    /// Resolve a blob reference value returned by [`Cd1File::value`].
    pub fn resolve_blob(&self, table: &Cd1Table, value: &Cd1Value) -> Option<Result<Vec<u8>>> {
        match value {
            Cd1Value::Blob(b) => Some(self.read_blob_data(table.blob_page, b.chunk, b.size)),
            _ => None,
        }
    }
}

fn parse_header_page_size(data: &[u8]) -> Result<u32> {
    if data.len() < PAGE_HEADER_SIZE {
        return Err(Cd1Error::Truncated);
    }
    let header: [u8; PAGE_HEADER_SIZE] = data[..PAGE_HEADER_SIZE].try_into().unwrap();
    let (_version, _total, page_size) = parse_header(&header, data.len() as u64)?;
    Ok(page_size)
}

fn parse_header(header: &[u8; PAGE_HEADER_SIZE], len: u64) -> Result<([u8; 4], u32, u32)> {
    if len < PAGE_HEADER_SIZE as u64 {
        return Err(Cd1Error::Truncated);
    }
    if &header[0..8] != b"1CDBMSV8" {
        return Err(Cd1Error::BadSignature(header[0..8].to_vec()));
    }
    let version = [header[8], header[9], header[10], header[11]];
    let version_str = format!("{}.{}.{}.{}", version[0], version[1], version[2], version[3]);
    if version_str != "8.3.8.0" && version_str != "8.2.14.0" {
        return Err(Cd1Error::UnsupportedVersion(version_str));
    }
    let total_pages = u32::from_le_bytes([header[0x0C], header[0x0D], header[0x0E], header[0x0F]]);
    let page_size = if version_str == "8.3.8.0" {
        u32::from_le_bytes([header[0x14], header[0x15], header[0x16], header[0x17]])
    } else {
        4096
    };
    if page_size < 4096 || page_size % 4 != 0 {
        return Err(Cd1Error::BadTableDescription(format!(
            "bad page size {}",
            page_size
        )));
    }
    Ok((version, total_pages, page_size))
}

fn read_backend_at(backend: &Backend, offset: u64, buf: &mut [u8]) -> Result<()> {
    let end = offset
        .checked_add(buf.len() as u64)
        .ok_or(Cd1Error::Truncated)?;
    if end > backend.len() {
        return Err(Cd1Error::Truncated);
    }
    match backend {
        Backend::Memory(data) => {
            let start = offset as usize;
            buf.copy_from_slice(&data[start..start + buf.len()]);
            Ok(())
        }
        Backend::File { file, .. } => {
            read_exact_at(file, buf, offset).map_err(|e| Cd1Error::Io(e.to_string()))
        }
    }
}

fn page_at(data: &[u8], page_size: u32, n: u32) -> Result<&[u8]> {
    let start = n as usize * page_size as usize;
    let end = start + page_size as usize;
    if end > data.len() {
        return Err(Cd1Error::Truncated);
    }
    Ok(&data[start..end])
}

/// Page list of an object stored at `page_num` plus its declared byte length.
fn object_page_list(data: &[u8], page_size: u32, page_num: u32) -> Result<(u16, usize, Vec<u32>)> {
    let header = page_at(data, page_size, page_num)?;
    if header.len() < PAGE_HEADER_SIZE || header[0] != 0x1C || header[1] != 0xFD {
        return Err(Cd1Error::BadSignature(
            header[..2.min(header.len())].to_vec(),
        ));
    }
    let fat_level = u16::from_le_bytes([header[2], header[3]]);
    let length = u64::from_le_bytes([
        header[16], header[17], header[18], header[19], header[20], header[21], header[22],
        header[23],
    ]) as usize;
    let n_entries = (page_size as usize - PAGE_HEADER_SIZE) / 4;
    let mut fat = Vec::with_capacity(n_entries);
    for i in 0..n_entries {
        let o = PAGE_HEADER_SIZE + i * 4;
        fat.push(u32::from_le_bytes([
            header[o],
            header[o + 1],
            header[o + 2],
            header[o + 3],
        ]));
    }
    let mut pages: Vec<u32> = Vec::new();
    match fat_level {
        0 => {
            let need = (length + page_size as usize - 1) / page_size as usize;
            pages.extend(fat.iter().take(need).copied());
        }
        1 => {
            for ip in fat {
                if ip == 0 {
                    break;
                }
                let buf = page_at(data, page_size, ip)?;
                for chunk in buf.chunks_exact(4) {
                    let v = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                    if v == 0 {
                        break;
                    }
                    pages.push(v);
                }
            }
        }
        other => {
            return Err(Cd1Error::BadValue(format!(
                "unsupported fat level {}",
                other
            )))
        }
    }
    Ok((fat_level, length, pages))
}

fn read_object_from(data: &[u8], page_size: u32, page_num: u32) -> Result<Vec<u8>> {
    let (_fat_level, length, pages) = object_page_list(data, page_size, page_num)?;
    let mut out = Vec::with_capacity(length);
    for p in pages {
        if out.len() >= length {
            break;
        }
        out.extend_from_slice(page_at(data, page_size, p)?);
    }
    out.truncate(length);
    Ok(out)
}

/// Payload bytes of one 256-byte blob chunk (`next:u32, size:i16, data[250]`).
const BLOB_PAYLOAD: usize = BLOB_CHUNK - 6;

/// Follow a `next/size` chunk chain of a blob object starting at `offset`
/// (chunk units) and return the concatenated payload.
fn read_blob_chain(obj: &[u8], offset: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut pos = offset;
    for _ in 0..1_000_000 {
        let start = pos.checked_mul(BLOB_CHUNK).ok_or(Cd1Error::Truncated)?;
        let end = start + BLOB_CHUNK;
        if end > obj.len() {
            return Err(Cd1Error::Truncated);
        }
        let block = &obj[start..end];
        let next = u32::from_le_bytes([block[0], block[1], block[2], block[3]]);
        let size = i16::from_le_bytes([block[4], block[5]]);
        if size < 0 {
            return Err(Cd1Error::BadValue("negative blob chunk size".into()));
        }
        let size = size as usize;
        if 6 + size > block.len() {
            return Err(Cd1Error::Truncated);
        }
        out.extend_from_slice(&block[6..6 + size]);
        if next == 0 {
            return Ok(out);
        }
        pos = next as usize;
    }
    Err(Cd1Error::BadValue("blob chain too long".into()))
}

/// Write `payload` as a chunk chain of a blob object at `offset` (chunk
/// units), growing `obj` with zero chunks as needed.
fn write_blob_chain(obj: &mut Vec<u8>, offset: usize, payload: &[u8]) {
    let chunks = payload.len().div_ceil(BLOB_PAYLOAD).max(1);
    let end = (offset + chunks) * BLOB_CHUNK;
    if obj.len() < end {
        obj.resize(end, 0);
    }
    for c in 0..chunks {
        let base = (offset + c) * BLOB_CHUNK;
        let next = if c + 1 < chunks {
            (offset + c + 1) as u32
        } else {
            0
        };
        let part = &payload[(c * BLOB_PAYLOAD).min(payload.len())..((c + 1) * BLOB_PAYLOAD).min(payload.len())];
        obj[base..base + 4].copy_from_slice(&next.to_le_bytes());
        obj[base + 4..base + 6].copy_from_slice(&(part.len() as i16).to_le_bytes());
        obj[base + 6..base + 6 + part.len()].copy_from_slice(part);
    }
}

/// Page signature of a reclaimed page (as found in real infobases: the
/// otherwise unused page 1 of the demo base is marked `1C FF`).
const FREE_PAGE_SIGNATURE: [u8; 2] = [0x1C, 0xFF];
/// File header field holding the number of free pages (u32). In the demo
/// infobase (441 pages) and the snapshot base (14 pages) it equals the number
/// of `1C FF` pages found in the file, so it is treated as the free-page count.
const FREE_PAGE_COUNT_OFFSET: usize = 0x10;

/// Collect the pages marked free (`1C FF` signature, payload zeroed).
///
/// Free pages are recovered by scanning the file instead of trusting a chain
/// head: the observed header only stores the count, and existing free pages
/// have a zero "next" pointer. A page only counts as free when everything
/// after the 8-byte header is zero, so data pages cannot be mistaken for free
/// ones by a chance signature.
fn scan_free_pages(data: &[u8], page_size: u32, total_pages: u32) -> Vec<u32> {
    let ps = page_size as usize;
    let mut out = Vec::new();
    for n in 0..total_pages {
        let start = n as usize * ps;
        let page = &data[start..start + ps];
        if page[0] == FREE_PAGE_SIGNATURE[0] && page[1] == FREE_PAGE_SIGNATURE[1] {
            if page[8..].iter().all(|&b| b == 0) {
                out.push(n);
            }
        }
    }
    out
}

/// Mutable copy of a `1Cv8.1CD` file used for write-back.
///
/// Only the *data objects* of existing tables are rewritten. Pages that an
/// object no longer needs are reclaimed: they are marked free (`1C FF`
/// signature, header free count updated) and reused by later writes before
/// the file is extended. Objects with FAT level 1 cannot grow (a clear error is
/// returned) and indexes/blobs are left untouched (see the module-level
/// limitations in the project docs).
pub struct Cd1Writer {
    data: Vec<u8>,
    page_size: u32,
    total_pages: u32,
    /// Pages available for reuse, in no particular order (LIFO).
    free_pages: Vec<u32>,
}

impl Cd1Writer {
    /// Clone the raw bytes of an opened file into a writable buffer.
    ///
    /// This is the one writer path that materializes the whole infobase image
    /// (write-back rewrites it in memory, exactly as before).
    pub fn new(file: &Cd1File) -> Cd1Writer {
        let data = file.all_bytes();
        let total_pages = (data.len() / file.page_size as usize) as u32;
        let free_pages = scan_free_pages(&data, file.page_size, total_pages);
        Cd1Writer {
            data,
            page_size: file.page_size,
            total_pages,
            free_pages,
        }
    }

    pub fn page_size(&self) -> u32 {
        self.page_size
    }

    pub fn total_pages(&self) -> u32 {
        self.total_pages
    }

    pub fn bytes(&self) -> &[u8] {
        &self.data
    }

    fn page(&self, n: u32) -> Result<&[u8]> {
        page_at(&self.data, self.page_size, n)
    }

    fn page_mut(&mut self, n: u32) -> Result<&mut [u8]> {
        let start = n as usize * self.page_size as usize;
        let end = start + self.page_size as usize;
        if end > self.data.len() {
            return Err(Cd1Error::Truncated);
        }
        Ok(&mut self.data[start..end])
    }

    pub fn read_object(&self, page_num: u32) -> Result<Vec<u8>> {
        read_object_from(&self.data, self.page_size, page_num)
    }

    /// Append `count` zero pages at the end of the file, updating the header
    /// page count. Returns the new page numbers.
    fn append_pages(&mut self, count: usize) -> Result<Vec<u32>> {
        if self.data.len() != self.total_pages as usize * self.page_size as usize {
            return Err(Cd1Error::BadValue(
                "cannot append pages: file is not page aligned".into(),
            ));
        }
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(self.total_pages);
            self.data
                .resize(self.data.len() + self.page_size as usize, 0);
            self.total_pages += 1;
        }
        self.data[0x0C..0x10].copy_from_slice(&self.total_pages.to_le_bytes());
        Ok(out)
    }

    /// Number of pages currently available for reuse.
    pub fn free_page_count(&self) -> usize {
        self.free_pages.len()
    }

    /// Keep the header free-page count in sync with the in-memory free list.
    fn sync_free_count(&mut self) {
        self.data[FREE_PAGE_COUNT_OFFSET..FREE_PAGE_COUNT_OFFSET + 4]
            .copy_from_slice(&(self.free_pages.len() as u32).to_le_bytes());
    }

    /// Mark `page` free and remember it for reuse.
    fn release_page(&mut self, page: u32) -> Result<()> {
        let p = self.page_mut(page)?;
        p.fill(0);
        p[0] = FREE_PAGE_SIGNATURE[0];
        p[1] = FREE_PAGE_SIGNATURE[1];
        self.free_pages.push(page);
        Ok(())
    }

    /// Replace the content of the object whose header lives at `page_num`.
    ///
    /// Existing data pages are reused when the new content fits; surplus pages
    /// are returned to the free list. When the object grows, pages from the
    /// free list are used before the file is extended. Only FAT level 0 objects
    /// are supported.
    pub fn write_object(&mut self, page_num: u32, content: &[u8]) -> Result<()> {
        let page_size = self.page_size as usize;
        let header = self.page(page_num)?.to_vec();
        if header.len() < PAGE_HEADER_SIZE || header[0] != 0x1C || header[1] != 0xFD {
            return Err(Cd1Error::BadSignature(
                header[..2.min(header.len())].to_vec(),
            ));
        }
        let fat_level = u16::from_le_bytes([header[2], header[3]]);
        if fat_level != 0 {
            return Err(Cd1Error::BadValue(format!(
                "writing an object with fat level {} is not supported (only level 0)",
                fat_level
            )));
        }
        let entries = (page_size - PAGE_HEADER_SIZE) / 4;
        let mut existing = Vec::new();
        for i in 0..entries {
            let o = PAGE_HEADER_SIZE + i * 4;
            let v = u32::from_le_bytes([
                header[o],
                header[o + 1],
                header[o + 2],
                header[o + 3],
            ]);
            if v == 0 {
                break;
            }
            existing.push(v);
        }
        let needed = if content.is_empty() {
            0
        } else {
            (content.len() + page_size - 1) / page_size
        };
        if needed > entries {
            return Err(Cd1Error::BadValue(format!(
                "object too large: {} pages but the header holds {} FAT entries",
                needed, entries
            )));
        }
        let mut free_changed = false;
        let pages: Vec<u32> = if needed <= existing.len() {
            // Keep the object's own pages, reclaim the surplus.
            let keep = existing[..needed].to_vec();
            for &p in &existing[needed..] {
                self.release_page(p)?;
                free_changed = true;
            }
            keep
        } else {
            let mut p = existing;
            let extra = needed - p.len();
            let mut to_append = 0;
            for _ in 0..extra {
                match self.free_pages.pop() {
                    Some(free) => {
                        p.push(free);
                        free_changed = true;
                    }
                    None => to_append += 1,
                }
            }
            if to_append > 0 {
                p.extend(self.append_pages(to_append)?);
            }
            p
        };
        if free_changed {
            self.sync_free_count();
        }
        for (i, &p) in pages.iter().enumerate() {
            let start = i * page_size;
            let end = (start + page_size).min(content.len());
            let dst = self.page_mut(p)?;
            let n = end - start;
            dst[..n].copy_from_slice(&content[start..end]);
            for b in &mut dst[n..] {
                *b = 0;
            }
        }
        let h = self.page_mut(page_num)?;
        h[16..24].copy_from_slice(&(content.len() as u64).to_le_bytes());
        for i in 0..entries {
            let o = PAGE_HEADER_SIZE + i * 4;
            let v = pages.get(i).copied().unwrap_or(0);
            h[o..o + 4].copy_from_slice(&v.to_le_bytes());
        }
        Ok(())
    }

    pub fn save(&self, path: &std::path::Path) -> Result<()> {
        std::fs::write(path, &self.data).map_err(|e| Cd1Error::Io(e.to_string()))
    }

    /// Rows of a table's data object, same layout as [`Cd1File::table_rows`].
    pub fn table_rows(&self, table: &Cd1Table) -> Result<Vec<Cd1Row>> {
        let data = self.read_object(table.data_page)?;
        let rl = table.row_length;
        if rl == 0 {
            return Ok(Vec::new());
        }
        Ok(data
            .chunks_exact(rl)
            .map(|chunk| Cd1Row {
                bytes: chunk.to_vec(),
            })
            .collect())
    }

    /// Serialize `rows` (all exactly `row_length` bytes) back into the table's
    /// data object.
    pub fn write_table_rows(&mut self, table: &Cd1Table, rows: &[Cd1Row]) -> Result<()> {
        let mut content = Vec::with_capacity(rows.len() * table.row_length);
        for row in rows {
            if row.bytes.len() != table.row_length {
                return Err(Cd1Error::BadValue(format!(
                    "table {}: row length {} != {}",
                    table.name,
                    row.bytes.len(),
                    table.row_length
                )));
            }
            content.extend_from_slice(&row.bytes);
        }
        self.write_object(table.data_page, &content)
    }

    // -- creating tables ----------------------------------------------------
    //
    // Research notes on the root object (page 2):
    // * the root object is a plain byte blob; its chunk 0 is unused (zero in
    //   both the demo infobase and the synthetic test files), chunk 1 starts
    //   the *directory* chain `next:u32, size:i16, data[250]`;
    // * the directory payload is `locale[32]`, `tables_count:i32`, then one
    //   `i32` chunk offset per table description (offsets are in 256-byte
    //   chunk units and may appear in any order - the demo base stores its
    //   second directory chunk at offset 110 while descriptions start at 2);
    // * every table description is itself a chunk chain in the same root
    //   object, holding the UTF-8 text `{"NAME",0,{"Fields",...},{"Indexes"...},
    //   {"Recordlock",...},{"Files",data_page,blob_page,index_page}}`;
    // * there is no explicit "free space" bookkeeping inside the root object:
    //   a description simply starts on the next free 256-byte chunk, and the
    //   whole object is rewritten as a unit. Growth of the root object is
    //   handled by [`Cd1Writer::write_object`], which reuses the object's own
    //   pages, then free pages, then appends at EOF.
    //
    // A new table therefore gets its own data and blob object pages and a new
    // description chunk chain; the directory is rebuilt (locale and existing
    // description bytes are copied verbatim, only the offsets change) and the
    // root object is written back through the normal page machinery.

    /// Take `count` pages from the free list, or append them at EOF.
    fn alloc_pages(&mut self, count: usize) -> Result<Vec<u32>> {
        let mut out = Vec::with_capacity(count);
        while out.len() < count {
            match self.free_pages.pop() {
                Some(p) => out.push(p),
                None => {
                    let need = count - out.len();
                    out.extend(self.append_pages(need)?);
                }
            }
        }
        self.sync_free_count();
        for &p in &out {
            self.page_mut(p)?.fill(0);
        }
        Ok(out)
    }

    /// Turn `page` into an empty FAT level 0 object header (`1C FD`, length 0).
    fn init_object_page(&mut self, page: u32) -> Result<()> {
        let p = self.page_mut(page)?;
        p.fill(0);
        p[0] = 0x1C;
        p[1] = 0xFD;
        // FAT level 0 (u16 @2), object length 0 (u64 @16), no FAT entries.
        Ok(())
    }

    /// Create a new empty table called `name` with the default schema
    /// `_IDRREF B(16)`, `_MARKED L`, `_VALUE NVC(100)` and return its
    /// description. See [`Cd1Writer::create_table_with_schema`].
    pub fn create_table(&mut self, name: &str) -> Result<Cd1Table> {
        self.create_table_with_schema(name, &default_field_specs())
    }

    /// Create a new empty table called `name` with the given field schema.
    ///
    /// The returned [`Cd1Table`] is the parsed description of the new table and
    /// can be passed to [`Cd1Writer::write_row`] / [`Cd1Writer::write_table_rows`].
    /// Every field keeps the row layout rules of existing tables (byte 0 is
    /// the row state marker, fields follow in declaration order, a nullable
    /// field starts with a one-byte NULL prefix).
    ///
    /// Duplicate table names are rejected case-insensitively, matching
    /// [`Cd1File::table`]; field names must be non-empty, unique
    /// case-insensitively and free of quotes/control characters.
    pub fn create_table_with_schema(
        &mut self,
        name: &str,
        fields: &[FieldSpec],
    ) -> Result<Cd1Table> {
        if name.is_empty() {
            return Err(Cd1Error::BadValue("table name is empty".into()));
        }
        if name.chars().any(|c| c == '"' || c.is_control()) {
            return Err(Cd1Error::BadValue(format!(
                "table name {:?} contains a quote or control character",
                name
            )));
        }
        validate_field_specs(fields)?;
        let root = self.read_object(ROOT_OBJECT_PAGE as u32)?;
        let dir = read_blob_chain(&root, 1)?;
        if dir.len() < 36 {
            return Err(Cd1Error::Truncated);
        }
        let mut locale = [0u8; 32];
        locale.copy_from_slice(&dir[..32]);
        let count = i32::from_le_bytes([dir[32], dir[33], dir[34], dir[35]]);
        if count < 0 || count as usize > 100_000 {
            return Err(Cd1Error::BadValue(format!("bad table count {}", count)));
        }
        if dir.len() < 36 + count as usize * 4 {
            return Err(Cd1Error::Truncated);
        }
        let mut descriptions = Vec::with_capacity(count as usize + 1);
        for i in 0..count as usize {
            let o = 36 + i * 4;
            let off =
                i32::from_le_bytes([dir[o], dir[o + 1], dir[o + 2], dir[o + 3]]) as usize;
            let raw = read_blob_chain(&root, off)?;
            let text = String::from_utf8_lossy(&raw).into_owned();
            let table = Cd1Table::parse(&text)?;
            if table.name.eq_ignore_ascii_case(name) {
                return Err(Cd1Error::BadValue(format!(
                    "table {} already exists",
                    table.name
                )));
            }
            descriptions.push(raw);
        }

        let pages = self.alloc_pages(2)?;
        let (data_page, blob_page) = (pages[0], pages[1]);
        self.init_object_page(data_page)?;
        self.init_object_page(blob_page)?;
        let description = table_description(name, data_page, blob_page, fields);
        descriptions.push(description.clone().into_bytes());

        let new_root = build_root_object(&root, &locale, &descriptions);
        self.write_object(ROOT_OBJECT_PAGE as u32, &new_root)?;
        Cd1Table::parse(&description)
    }

    /// Append one field to an existing table and migrate its rows.
    ///
    /// The table description in the root object is rewritten with the new
    /// field at the end of its `Fields` array (before the `Indexes`,
    /// `Recordlock` and `Files` sections), and every row of the data object is
    /// read with the old description and rewritten with the new one. The new
    /// field holds its type default, which is the all-zero encoding: `0` for
    /// numbers, `false`, an empty string, a null blob reference, or `NULL` for
    /// a nullable field (its one-byte NULL prefix stays 0). Empty row slots
    /// remain empty.
    ///
    /// Order/layout rules:
    /// * fields are laid out in declaration order after the one-byte row state
    ///   marker, so appending a field grows [`Cd1Table::row_length`] and leaves
    ///   every existing field offset unchanged;
    /// * `RV` (`FieldType::Version`) is the one field pinned by the layout: it
    ///   always occupies bytes 1..17 and moves all other fields to offset 17,
    ///   wherever it appears in the list. A table keeps its existing `RV`
    ///   field untouched, but adding a new one is rejected
    ///   ([`Cd1Error::BadValue`]) because it would shift the row start of all
    ///   existing data;
    /// * a nullable field starts with a one-byte NULL prefix, so its default is
    ///   `NULL`.
    ///
    /// The data object and the root object are written back through
    /// [`Cd1Writer::write_object`], so FAT chains and the header page/free
    /// counts stay consistent. The source [`Cd1File`] is only read. The index
    /// object (if any) is not rebuilt, like the other write paths of this
    /// module.
    pub fn add_field(&mut self, table_name: &str, field: FieldSpec) -> Result<Cd1Table> {
        validate_field_specs(std::slice::from_ref(&field))?;
        if field.ftype == FieldType::Version {
            return Err(Cd1Error::BadValue(format!(
                "{}.{}: adding an RV field is not supported (it would move the row start)",
                table_name, field.name
            )));
        }
        let root = self.read_object(ROOT_OBJECT_PAGE as u32)?;
        let dir = read_blob_chain(&root, 1)?;
        if dir.len() < 36 {
            return Err(Cd1Error::Truncated);
        }
        let mut locale = [0u8; 32];
        locale.copy_from_slice(&dir[..32]);
        let count = i32::from_le_bytes([dir[32], dir[33], dir[34], dir[35]]);
        if count < 0 || count as usize > 100_000 {
            return Err(Cd1Error::BadValue(format!("bad table count {}", count)));
        }
        let count = count as usize;
        if dir.len() < 36 + count * 4 {
            return Err(Cd1Error::Truncated);
        }
        let mut descriptions = Vec::with_capacity(count);
        let mut target: Option<(usize, Cd1Table, String)> = None;
        for i in 0..count {
            let o = 36 + i * 4;
            let off = i32::from_le_bytes([dir[o], dir[o + 1], dir[o + 2], dir[o + 3]]) as usize;
            let raw = read_blob_chain(&root, off)?;
            let text = String::from_utf8_lossy(&raw).into_owned();
            let table = Cd1Table::parse(&text)?;
            if target.is_none() && table.name.eq_ignore_ascii_case(table_name) {
                target = Some((i, table, text));
            }
            descriptions.push(raw);
        }
        let Some((index, old_table, old_text)) = target else {
            return Err(Cd1Error::BadValue(format!(
                "table {} does not exist",
                table_name
            )));
        };
        if old_table
            .fields
            .iter()
            .any(|f| f.name.eq_ignore_ascii_case(&field.name))
        {
            return Err(Cd1Error::BadValue(format!(
                "{}.{}: field already exists",
                old_table.name, field.name
            )));
        }

        let new_text = append_field_to_description(&old_text, &field)?;
        let new_table = Cd1Table::parse(&new_text)?;
        for f in &old_table.fields {
            match new_table.field(&f.name) {
                Some(nf) if nf.data_offset == f.data_offset && nf.data_length == f.data_length => {}
                _ => {
                    return Err(Cd1Error::BadValue(format!(
                        "{}: existing field {} changed layout",
                        old_table.name, f.name
                    )))
                }
            }
        }
        let new_field = new_table
            .field(&field.name)
            .ok_or_else(|| Cd1Error::BadTableDescription(format!("{}: new field missing", table_name)))?
            .clone();
        let default = encode_field(&new_field, &Cd1Value::Null)?;

        let old_rows = self.table_rows(&old_table)?;
        let mut content = Vec::with_capacity(old_rows.len() * new_table.row_length);
        for row in &old_rows {
            let mut bytes = vec![0u8; new_table.row_length];
            if row.is_empty() {
                bytes[0] = 1;
            } else {
                for f in &old_table.fields {
                    let nf = new_table.field(&f.name).ok_or_else(|| {
                        Cd1Error::BadTableDescription(format!("{}: field {} lost", table_name, f.name))
                    })?;
                    if nf.data_length != f.data_length {
                        return Err(Cd1Error::BadValue(format!(
                            "{}: field {} has a different size in the new layout",
                            table_name, f.name
                        )));
                    }
                    let src_end = f.data_offset + f.data_length;
                    if src_end > row.bytes.len() {
                        return Err(Cd1Error::Truncated);
                    }
                    let dst = nf.data_offset;
                    bytes[dst..dst + nf.data_length]
                        .copy_from_slice(&row.bytes[f.data_offset..src_end]);
                }
                let dst = new_field.data_offset;
                bytes[dst..dst + new_field.data_length].copy_from_slice(&default);
            }
            content.extend_from_slice(&bytes);
        }

        descriptions[index] = new_text.into_bytes();
        let new_root = build_root_object(&root, &locale, &descriptions);
        self.write_object(old_table.data_page, &content)?;
        self.write_object(ROOT_OBJECT_PAGE as u32, &new_root)?;
        Ok(new_table)
    }

    /// Append one live row to `table`, setting the given named fields.
    ///
    /// The row starts zeroed (byte 0 = 0, i.e. not an empty slot) and is
    /// written together with the existing rows through
    /// [`Cd1Writer::write_table_rows`].
    pub fn write_row(
        &mut self,
        table: &Cd1Table,
        values: &[(&str, Cd1Value)],
    ) -> Result<Cd1Row> {
        let mut rows = self.table_rows(table)?;
        let mut row = Cd1Row {
            bytes: vec![0u8; table.row_length],
        };
        for (name, value) in values {
            self.set_row_value(table, &mut row, name, value)?;
        }
        rows.push(row.clone());
        self.write_table_rows(table, &rows)?;
        Ok(row)
    }

    /// Encode `value` into `row` at the position of `field_name`.
    pub fn set_row_value(
        &self,
        table: &Cd1Table,
        row: &mut Cd1Row,
        field_name: &str,
        value: &Cd1Value,
    ) -> Result<()> {
        let field = table
            .field(field_name)
            .ok_or_else(|| Cd1Error::BadValue(format!("no field {}", field_name)))?;
        let encoded = encode_field(field, value)?;
        let start = field.data_offset;
        let end = start + field.data_length;
        if end > row.bytes.len() {
            return Err(Cd1Error::Truncated);
        }
        row.bytes[start..end].copy_from_slice(&encoded);
        Ok(())
    }

    /// Store `payload` in a blob-backed field (`NT`/`I`) of one row.
    ///
    /// The bytes are appended to the table's blob object as a fresh chain of
    /// 256-byte chunks (`next:u32, size:i16, data[250]`) and the row's 8-byte
    /// `(chunk offset, size)` reference is updated with [`Cd1Writer::set_row_value`].
    /// The blob object is rewritten with [`Cd1Writer::write_object`], so new
    /// pages are appended and the header/FAT is updated by the existing writer
    /// machinery. The old blob chain is *not* reclaimed (the file only grows).
    ///
    /// The caller still has to persist the modified rows, usually with
    /// [`Cd1Writer::write_table_rows`]. An empty payload stores the null
    /// reference `(0, 0)`.
    ///
    /// Errors: the field must be `NT`/`I`, the table must have a blob object,
    /// and that object must use FAT level 0 (the only layout `write_object`
    /// supports).
    pub fn rewrite_blob_field(
        &mut self,
        table: &Cd1Table,
        row: &mut Cd1Row,
        field_name: &str,
        payload: &[u8],
    ) -> Result<()> {
        let field = table
            .field(field_name)
            .ok_or_else(|| Cd1Error::BadValue(format!("no field {}", field_name)))?;
        if !matches!(field.ftype, FieldType::Number64 | FieldType::Integer64) {
            return Err(Cd1Error::BadValue(format!(
                "{}.{}: only NT/I blob fields can be rewritten, got {:?}",
                table.name, field_name, field.ftype
            )));
        }
        let text = field.ftype == FieldType::Number64;
        if payload.is_empty() {
            return self.set_row_value(
                table,
                row,
                field_name,
                &Cd1Value::Blob(Cd1BlobRef {
                    chunk: 0,
                    size: 0,
                    text,
                }),
            );
        }
        if payload.len() > u32::MAX as usize {
            return Err(Cd1Error::BadValue(format!(
                "{}.{}: payload of {} bytes does not fit a blob reference",
                table.name,
                field_name,
                payload.len()
            )));
        }
        if table.blob_page == 0 {
            return Err(Cd1Error::BadValue(format!(
                "{}: table has no blob object to store {}",
                table.name, field_name
            )));
        }
        let mut obj = self.read_object(table.blob_page)?;
        // Start a new chain on the next 256-byte chunk boundary so existing
        // blobs stay byte-for-byte intact.
        let start_chunk = obj.len().div_ceil(BLOB_CHUNK);
        if start_chunk > u32::MAX as usize {
            return Err(Cd1Error::BadValue("blob object is too large".into()));
        }
        obj.resize(start_chunk * BLOB_CHUNK, 0);
        let parts: Vec<&[u8]> = payload.chunks(BLOB_CHUNK - 6).collect();
        let start = obj.len();
        obj.resize(start + parts.len() * BLOB_CHUNK, 0);
        for (i, part) in parts.iter().enumerate() {
            let base = start + i * BLOB_CHUNK;
            let next = if i + 1 < parts.len() {
                (start_chunk + i + 1) as u32
            } else {
                0
            };
            obj[base..base + 4].copy_from_slice(&next.to_le_bytes());
            obj[base + 4..base + 6].copy_from_slice(&(part.len() as i16).to_le_bytes());
            obj[base + 6..base + 6 + part.len()].copy_from_slice(part);
        }
        self.write_object(table.blob_page, &obj)?;
        self.set_row_value(
            table,
            row,
            field_name,
            &Cd1Value::Blob(Cd1BlobRef {
                chunk: start_chunk as u32,
                size: payload.len() as u32,
                text,
            }),
        )
    }
}

/// One `{"Name","Type",null_flag,length,precision,"CS"|"CI"}` line.
fn field_line(f: &FieldSpec) -> String {
    format!(
        "{{\"{}\",\"{}\",{}, {}, {}, \"{}\"}}",
        f.name,
        f.type_code(),
        if f.null_exists { 1 } else { 0 },
        f.length,
        f.precision,
        if f.case_sensitive { "CS" } else { "CI" }
    )
}

/// Description text of a newly created table from its field schema.
fn table_description(name: &str, data_page: u32, blob_page: u32, fields: &[FieldSpec]) -> String {
    let field_lines: Vec<String> = fields.iter().map(field_line).collect();
    format!(
        "{{\"{}\",0,\n{{\"Fields\",\n{}}},\n{{\"Indexes\"}},\n{{\"Recordlock\",\"0\"}},\n{{\"Files\",{}, {},0}}\n}}",
        name,
        field_lines.join(",\n"),
        data_page,
        blob_page
    )
}

/// Insert `field` at the end of the `Fields` array of an existing table
/// description. Everything else (indexes, record lock, files) is kept as is.
fn append_field_to_description(desc: &str, field: &FieldSpec) -> Result<String> {
    let marker = desc
        .find("{\"Fields\"")
        .ok_or_else(|| Cd1Error::BadTableDescription("no Fields".into()))?;
    let mut depth = 0i32;
    let mut close = None;
    for (i, ch) in desc[marker..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(marker + i);
                    break;
                }
            }
            _ => {}
        }
    }
    let close =
        close.ok_or_else(|| Cd1Error::BadTableDescription("unterminated Fields".into()))?;
    let after_marker = marker + "{\"Fields\"".len();
    let mut lines: Vec<String> = desc[after_marker..close]
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with('{'))
        .map(|l| l.trim_end_matches(',').to_string())
        .collect();
    lines.push(field_line(field));
    let mut out = String::with_capacity(desc.len() + field_line(field).len() + 2);
    out.push_str(&desc[..after_marker]);
    out.push_str(",\n");
    out.push_str(&lines.join(",\n"));
    out.push('\n');
    out.push_str(&desc[close..]);
    Ok(out)
}

/// Rebuild the root object: keep chunk 0, lay the directory out from chunk 1,
/// then place every description chain after it. Existing description bytes are
/// copied verbatim, only their chunk offsets change.
fn build_root_object(old_root: &[u8], locale: &[u8; 32], descriptions: &[Vec<u8>]) -> Vec<u8> {
    let count = descriptions.len();
    let dir_len = 36 + count * 4;
    let dir_chunks = dir_len.div_ceil(BLOB_PAYLOAD);
    let mut offsets = Vec::with_capacity(count);
    let mut cursor = 1 + dir_chunks;
    for d in descriptions {
        offsets.push(cursor as i32);
        cursor += d.len().div_ceil(BLOB_PAYLOAD).max(1);
    }
    let mut dir = Vec::with_capacity(dir_len);
    dir.extend_from_slice(locale);
    dir.extend_from_slice(&(count as i32).to_le_bytes());
    for o in &offsets {
        dir.extend_from_slice(&o.to_le_bytes());
    }

    let mut root = vec![0u8; BLOB_CHUNK];
    if old_root.len() >= BLOB_CHUNK {
        root[..BLOB_CHUNK].copy_from_slice(&old_root[..BLOB_CHUNK]);
    }
    write_blob_chain(&mut root, 1, &dir);
    for (i, d) in descriptions.iter().enumerate() {
        write_blob_chain(&mut root, offsets[i] as usize, d);
    }
    root
}

/// Inverse of [`decode_field`]: produce exactly `field.data_length` bytes,
/// including the optional NULL prefix byte.
fn encode_field(field: &Cd1Field, value: &Cd1Value) -> Result<Vec<u8>> {
    let mut out = vec![0u8; field.data_length];
    let prefix = if field.null_exists { 1 } else { 0 };
    if matches!(value, Cd1Value::Null) {
        // NULL prefix stays 0; fields without a null flag are written as zeros.
        return Ok(out);
    }
    if field.null_exists {
        out[0] = 1;
    }
    let base = &mut out[prefix..];
    match field.ftype {
        FieldType::Binary => {
            let Cd1Value::Binary(bytes) = value else {
                return Err(Cd1Error::BadValue(format!(
                    "{}: expected binary, got {:?}",
                    field.name, value
                )));
            };
            let payload = if field.is_variable_binary() {
                if bytes.len() > field.length as usize || bytes.len() > base.len() - 2 {
                    return Err(Cd1Error::BadValue(format!(
                        "{}: {} bytes do not fit VB({})",
                        field.name,
                        bytes.len(),
                        field.length
                    )));
                }
                base[0..2].copy_from_slice(&(bytes.len() as u16).to_le_bytes());
                &mut base[2..]
            } else {
                base
            };
            if bytes.len() > payload.len() {
                return Err(Cd1Error::BadValue(format!(
                    "{}: {} bytes do not fit {}",
                    field.name,
                    bytes.len(),
                    payload.len()
                )));
            }
            payload[..bytes.len()].copy_from_slice(bytes);
        }
        FieldType::Bool => {
            let Cd1Value::Bool(b) = value else {
                return Err(Cd1Error::BadValue(format!(
                    "{}: expected bool, got {:?}",
                    field.name, value
                )));
            };
            base[0] = *b as u8;
        }
        FieldType::Numeric => {
            let n = match value {
                Cd1Value::Number(n) => *n,
                other => {
                    return Err(Cd1Error::BadValue(format!(
                        "{}: expected number, got {:?}",
                        field.name, other
                    )))
                }
            };
            let encoded = encode_bcd(n, field)?;
            if encoded.len() > base.len() {
                return Err(Cd1Error::BadValue(format!(
                    "{}: numeric encoding is {} bytes, field holds {}",
                    field.name,
                    encoded.len(),
                    base.len()
                )));
            }
            base[..encoded.len()].copy_from_slice(&encoded);
        }
        FieldType::TextVar => {
            let Cd1Value::Text(s) = value else {
                return Err(Cd1Error::BadValue(format!(
                    "{}: expected text, got {:?}",
                    field.name, value
                )));
            };
            let units: Vec<u16> = s.encode_utf16().collect();
            if 2 + units.len() * 2 > base.len() {
                return Err(Cd1Error::BadValue(format!(
                    "{}: text of {} chars does not fit {}",
                    field.name,
                    units.len(),
                    (base.len() - 2) / 2
                )));
            }
            base[0..2].copy_from_slice(&(units.len() as u16).to_le_bytes());
            for (i, u) in units.iter().enumerate() {
                base[2 + i * 2..4 + i * 2].copy_from_slice(&u.to_le_bytes());
            }
        }
        FieldType::TextFixed => {
            let Cd1Value::Text(s) = value else {
                return Err(Cd1Error::BadValue(format!(
                    "{}: expected text, got {:?}",
                    field.name, value
                )));
            };
            let units: Vec<u16> = s.encode_utf16().collect();
            if units.len() * 2 > base.len() {
                return Err(Cd1Error::BadValue(format!(
                    "{}: text of {} chars does not fit {}",
                    field.name,
                    units.len(),
                    base.len() / 2
                )));
            }
            for (i, u) in units.iter().enumerate() {
                base[i * 2..i * 2 + 2].copy_from_slice(&u.to_le_bytes());
            }
        }
        FieldType::Version => {
            let Cd1Value::Version(v) = value else {
                return Err(Cd1Error::BadValue(format!(
                    "{}: expected version, got {:?}",
                    field.name, value
                )));
            };
            let parts: Vec<i32> = v
                .split('.')
                .map(|p| p.parse::<i32>().unwrap_or(0))
                .collect();
            for i in 0..4 {
                let n = parts.get(i).copied().unwrap_or(0);
                base[i * 4..i * 4 + 4].copy_from_slice(&n.to_le_bytes());
            }
        }
        FieldType::Number64 | FieldType::Integer64 => {
            if let Cd1Value::Blob(b) = value {
                base[0..4].copy_from_slice(&b.chunk.to_le_bytes());
                base[4..8].copy_from_slice(&b.size.to_le_bytes());
            }
        }
        FieldType::DateTime => {
            let Cd1Value::DateTime(dt) = value else {
                return Err(Cd1Error::BadValue(format!(
                    "{}: expected date, got {:?}",
                    field.name, value
                )));
            };
            let digits = format!(
                "{:04}{:02}{:02}{:02}{:02}{:02}",
                dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second
            );
            for (i, pair) in digits.as_bytes().chunks(2).enumerate() {
                let s = std::str::from_utf8(pair)
                    .map_err(|_| Cd1Error::BadValue("date digits".into()))?;
                base[i] = u8::from_str_radix(s, 16)
                    .map_err(|_| Cd1Error::BadValue(format!("bad date digits {}", s)))?;
            }
        }
    }
    Ok(out)
}

/// Packed-BCD number: sign nibble (`1` positive, `0` negative), `length`
/// decimal digits, zero pad to a whole number of bytes.
fn encode_bcd(value: f64, field: &Cd1Field) -> Result<Vec<u8>> {
    if !value.is_finite() {
        return Err(Cd1Error::BadValue(format!(
            "{}: non-finite number {}",
            field.name, value
        )));
    }
    let length = field.length as usize;
    let precision = field.precision as usize;
    let factor = 10f64.powi(precision as i32);
    let scaled = (value.abs() * factor).round();
    if scaled >= 10f64.powi(length as i32) {
        return Err(Cd1Error::BadValue(format!(
            "{}: number {} does not fit {} digits (precision {})",
            field.name, value, length, precision
        )));
    }
    let digits = format!("{:0width$}", scaled as u128, width = length);
    let sign = if value < 0.0 && scaled != 0.0 { '0' } else { '1' };
    let mut hex = format!("{}{}", sign, digits);
    if hex.len() % 2 == 1 {
        hex.push('0');
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    for pair in hex.as_bytes().chunks(2) {
        let s = std::str::from_utf8(pair)
            .map_err(|_| Cd1Error::BadValue("bcd digits".into()))?;
        out.push(
            u8::from_str_radix(s, 16)
                .map_err(|_| Cd1Error::BadValue(format!("bad bcd digits {}", s)))?,
        );
    }
    Ok(out)
}

fn decode_field(field: &Cd1Field, buf: &[u8]) -> Result<Cd1Value> {
    match field.ftype {
        FieldType::Binary => {
            if field.is_variable_binary() {
                if buf.len() < 2 {
                    return Err(Cd1Error::Truncated);
                }
                let n = u16::from_le_bytes([buf[0], buf[1]]) as usize;
                if n > field.length as usize || 2 + n > buf.len() {
                    return Err(Cd1Error::BadValue(format!(
                        "{}: bad VB length {} (max {}, slot {})",
                        field.name,
                        n,
                        field.length,
                        buf.len()
                    )));
                }
                Ok(Cd1Value::Binary(buf[2..2 + n].to_vec()))
            } else {
                Ok(Cd1Value::Binary(buf.to_vec()))
            }
        }
        FieldType::Bool => Ok(Cd1Value::Bool(buf.first().copied().unwrap_or(0) != 0)),
        FieldType::Numeric => {
            let hex: String = buf.iter().map(|b| format!("{:02X}", b)).collect();
            let length = field.length as usize;
            if hex.len() < length + 1 {
                return Err(Cd1Error::BadValue("numeric field too short".into()));
            }
            let negative = &hex[0..1] == "0";
            let digits = &hex[1..1 + length];
            let precision = field.precision as usize;
            let (int_part, frac_part) = if precision > 0 && precision <= digits.len() {
                digits.split_at(digits.len() - precision)
            } else {
                (digits, "")
            };
            let mut s = String::new();
            if negative {
                s.push('-');
            }
            s.push_str(int_part.trim_start_matches('0'));
            if s.is_empty() || s == "-" {
                s.push('0');
            }
            if !frac_part.is_empty() {
                s.push('.');
                s.push_str(frac_part);
            }
            let n: f64 = s
                .parse()
                .map_err(|_| Cd1Error::BadValue(format!("bad numeric {}", s)))?;
            Ok(Cd1Value::Number(n))
        }
        FieldType::TextVar => {
            if buf.len() < 2 {
                return Ok(Cd1Value::Text(String::new()));
            }
            let n = u16::from_le_bytes([buf[0], buf[1]]) as usize;
            let need = 2 + n * 2;
            if need > buf.len() {
                return Err(Cd1Error::Truncated);
            }
            let units: Vec<u16> = buf[2..need]
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            Ok(Cd1Value::Text(String::from_utf16_lossy(&units)))
        }
        FieldType::TextFixed => {
            let units: Vec<u16> = buf
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            let s = String::from_utf16_lossy(&units);
            Ok(Cd1Value::Text(s.trim_end_matches('\0').to_string()))
        }
        FieldType::Version => {
            if buf.len() < 16 {
                return Err(Cd1Error::Truncated);
            }
            let mut parts = Vec::new();
            for i in 0..4 {
                let v = i32::from_le_bytes([
                    buf[i * 4],
                    buf[i * 4 + 1],
                    buf[i * 4 + 2],
                    buf[i * 4 + 3],
                ]);
                parts.push(v.to_string());
            }
            Ok(Cd1Value::Version(parts.join(".")))
        }
        FieldType::Number64 | FieldType::Integer64 => {
            if buf.len() < 8 {
                return Err(Cd1Error::Truncated);
            }
            let chunk = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
            let size = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
            Ok(Cd1Value::Blob(Cd1BlobRef {
                chunk,
                size,
                text: field.ftype == FieldType::Number64,
            }))
        }
        FieldType::DateTime => {
            if buf.len() < 7 {
                return Err(Cd1Error::Truncated);
            }
            if buf[0] == 0 && buf[1] == 0 {
                return Ok(Cd1Value::Null);
            }
            let hex: String = buf.iter().map(|b| format!("{:02X}", b)).collect();
            // "YYYYMMDDHHMMSS" (14 BCD digits).
            let num = |a: usize, b: usize| -> Result<u32> {
                hex[a..b]
                    .parse::<u32>()
                    .map_err(|_| Cd1Error::BadValue(format!("bad date digits {}", hex)))
            };
            Ok(Cd1Value::DateTime(DateTime {
                year: num(0, 4)? as u16,
                month: num(4, 6)? as u8,
                day: num(6, 8)? as u8,
                hour: num(8, 10)? as u8,
                minute: num(10, 12)? as u8,
                second: num(12, 14)? as u8,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_TABLE: &str = "{\"_Document56\",0,\n{\"Fields\",\n{\"_IDRREF\",\"B\",0,16,0,\"CS\"},\n{\"_VERSION\",\"RV\",0,0,0,\"CS\"},\n{\"_MARKED\",\"L\",0,0,0,\"CS\"},\n{\"_DATE_TIME\",\"DT\",0,0,0,\"CS\"},\n{\"_NUMBER\",\"NVC\",0,9,0,\"CI\"},\n{\"_POSTED\",\"L\",0,0,0,\"CS\"}\n},\n{\"Indexes\",\n{\"_IDRREFIDX\",1,\n{\"_IDRREF\",16}\n}\n},\n{\"Recordlock\",\"0\"},\n{\"Files\",421,0,422}\n}";

    #[test]
    fn parses_table_description() {
        let t = Cd1Table::parse(SAMPLE_TABLE).unwrap();
        assert_eq!(t.name, "_Document56");
        assert_eq!((t.data_page, t.blob_page, t.index_page), (421, 0, 422));
        assert_eq!(t.fields.len(), 6);
        assert_eq!(t.fields[0].name, "_IDRREF");
        assert_eq!(t.fields[0].data_offset, 17);
        assert_eq!(t.fields[0].data_length, 16);
        let ver = t.field("_VERSION").unwrap();
        assert_eq!((ver.data_offset, ver.data_length), (1, 16));
        let marked = t.field("_MARKED").unwrap();
        assert_eq!((marked.data_offset, marked.data_length), (33, 1));
        let dt = t.field("_DATE_TIME").unwrap();
        assert_eq!((dt.data_offset, dt.data_length), (34, 7));
        let number = t.field("_NUMBER").unwrap();
        assert_eq!((number.data_offset, number.data_length), (41, 20));
        assert_eq!(t.row_length, 62);
    }

    #[test]
    fn decodes_numeric_bcd() {
        let field = Cd1Field {
            name: "N".into(),
            ftype: FieldType::Numeric,
            null_exists: false,
            length: 10,
            precision: 2,
            case_sensitive: true,
            data_offset: 0,
            data_length: 6,
        };
        // positive 12345.67 -> nibbles 1 + "0001234567" + pad 0
        let buf = [0x10, 0x00, 0x12, 0x34, 0x56, 0x70];
        // hex = "100012345670"; digits = hex[1..11] = "0001234567"
        match decode_field(&field, &buf).unwrap() {
            Cd1Value::Number(n) => assert!((n - 12345.67).abs() < 1e-6),
            other => panic!("unexpected {:?}", other),
        }
    }

    #[test]
    fn decodes_date_time() {
        let field = Cd1Field {
            name: "D".into(),
            ftype: FieldType::DateTime,
            null_exists: false,
            length: 0,
            precision: 0,
            case_sensitive: true,
            data_offset: 0,
            data_length: 7,
        };
        let buf = [0x20, 0x26, 0x12, 0x15, 0x13, 0x19, 0x13];
        match decode_field(&field, &buf).unwrap() {
            Cd1Value::DateTime(d) => {
                assert_eq!(d.to_string(), "15.12.2026 13:19:13");
            }
            other => panic!("unexpected {:?}", other),
        }
        let zero = [0u8; 7];
        assert_eq!(decode_field(&field, &zero).unwrap(), Cd1Value::Null);
    }

    #[test]
    fn decodes_nvc() {
        let field = Cd1Field {
            name: "S".into(),
            ftype: FieldType::TextVar,
            null_exists: false,
            length: 9,
            precision: 0,
            case_sensitive: true,
            data_offset: 0,
            data_length: 20,
        };
        let mut buf = vec![0u8; 20];
        buf[0] = 3;
        for (i, ch) in "000".encode_utf16().enumerate() {
            buf[2 + i * 2..4 + i * 2].copy_from_slice(&ch.to_le_bytes());
        }
        assert_eq!(
            decode_field(&field, &buf).unwrap(),
            Cd1Value::Text("000".into())
        );
    }

    #[test]
    fn parses_vb_field_layout() {
        // Real shape from the accounting infobase's BINARYDATA table.
        let desc = "{\"BINARYDATA\",0,\n{\"Fields\",\n{\"F_KEY\",\"VB\",0,16,0,\"CS\"},\n{\"F_OFF\",\"N\",0,18,0,\"CS\"},\n{\"F_DATA\",\"I\",0,0,0,\"CS\"}\n},\n{\"Indexes\"},\n{\"Recordlock\",\"0\"},\n{\"Files\",10,11,12}\n}";
        let t = Cd1Table::parse(desc).unwrap();
        assert_eq!(t.row_length, 37);
        let key = t.field("F_KEY").unwrap();
        assert_eq!(key.ftype, FieldType::Binary);
        assert!(key.is_variable_binary());
        assert_eq!((key.data_offset, key.data_length), (1, 18));
        let off = t.field("F_OFF").unwrap();
        assert!(!off.is_variable_binary());
        assert_eq!((off.data_offset, off.data_length), (19, 10));
        assert_eq!(t.field("F_DATA").unwrap().data_offset, 29);
    }

    #[test]
    fn decodes_and_encodes_vb() {
        let field = Cd1Field {
            name: "F_KEY".into(),
            ftype: FieldType::Binary,
            null_exists: false,
            length: 16,
            precision: 0,
            case_sensitive: true,
            data_offset: 0,
            data_length: 18,
        };
        // u16 length prefix 3, then three bytes, then padding.
        let buf = [
            0x03, 0x00, 0xAA, 0xBB, 0xCC, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        assert_eq!(
            decode_field(&field, &buf).unwrap(),
            Cd1Value::Binary(vec![0xAA, 0xBB, 0xCC])
        );
        // Empty value: prefix 0.
        assert_eq!(
            decode_field(&field, &[0u8; 18]).unwrap(),
            Cd1Value::Binary(Vec::new())
        );
        // Prefix larger than the field's max length is rejected.
        let mut bad = [0u8; 18];
        bad[0] = 17;
        assert!(decode_field(&field, &bad).is_err());

        let encoded = encode_field(&field, &Cd1Value::Binary(vec![1, 2, 3])).unwrap();
        assert_eq!(&encoded[..5], &[3, 0, 1, 2, 3]);
        assert_eq!(
            decode_field(&field, &encoded).unwrap(),
            Cd1Value::Binary(vec![1, 2, 3])
        );
        assert!(encode_field(&field, &Cd1Value::Binary(vec![0; 17])).is_err());

        // A fixed B(16) field is not treated as VB: no prefix is stripped.
        let fixed = Cd1Field {
            length: 16,
            data_length: 16,
            ..field.clone()
        };
        assert!(!fixed.is_variable_binary());
        assert_eq!(
            decode_field(&fixed, &[0x03, 0x00, 0xAA, 0xBB]).unwrap(),
            Cd1Value::Binary(vec![0x03, 0x00, 0xAA, 0xBB])
        );
    }

    #[test]
    fn encodes_values_back_to_field_bytes() {
        let num = Cd1Field {
            name: "N".into(),
            ftype: FieldType::Numeric,
            null_exists: false,
            length: 10,
            precision: 2,
            case_sensitive: true,
            data_offset: 0,
            data_length: 6,
        };
        let encoded = encode_field(&num, &Cd1Value::Number(12345.67)).unwrap();
        assert_eq!(encoded, vec![0x10, 0x00, 0x12, 0x34, 0x56, 0x70]);
        assert_eq!(
            decode_field(&num, &encoded).unwrap(),
            Cd1Value::Number(12345.67)
        );
        let negative = encode_field(&num, &Cd1Value::Number(-1.5)).unwrap();
        match decode_field(&num, &negative).unwrap() {
            Cd1Value::Number(n) => assert!((n + 1.5).abs() < 1e-9),
            other => panic!("unexpected {:?}", other),
        }
        assert!(encode_field(&num, &Cd1Value::Number(1e12)).is_err());

        let date = Cd1Field {
            name: "D".into(),
            ftype: FieldType::DateTime,
            null_exists: false,
            length: 0,
            precision: 0,
            case_sensitive: true,
            data_offset: 0,
            data_length: 7,
        };
        let dt = DateTime {
            year: 2026,
            month: 12,
            day: 15,
            hour: 13,
            minute: 19,
            second: 13,
        };
        let encoded = encode_field(&date, &Cd1Value::DateTime(dt)).unwrap();
        assert_eq!(decode_field(&date, &encoded).unwrap(), Cd1Value::DateTime(dt));

        let text = Cd1Field {
            name: "S".into(),
            ftype: FieldType::TextVar,
            null_exists: false,
            length: 9,
            precision: 0,
            case_sensitive: true,
            data_offset: 0,
            data_length: 20,
        };
        let encoded = encode_field(&text, &Cd1Value::Text("000000123".into())).unwrap();
        assert_eq!(
            decode_field(&text, &encoded).unwrap(),
            Cd1Value::Text("000000123".into())
        );
        assert!(encode_field(&text, &Cd1Value::Text("1234567890".into())).is_err());
    }

    // -- page reuse / space reclamation -------------------------------------

    const TEST_PAGE: usize = 4096;

    /// Table description with a 16-byte binary id and a 9-char text field
    /// (row length 37), pointing `Files` at `data_page`.
    fn describe_test_table(name: &str, data_page: u32) -> String {
        format!(
            "{{\"{}\",0,\n{{\"Fields\",\n{{\"_IDRREF\",\"B\",0,16,0,\"CS\"}},\n{{\"_NUMBER\",\"NVC\",0,9,0,\"CI\"}}\n}},\n{{\"Indexes\",\n{{\"_IDRREFIDX\",1,\n{{\"_IDRREF\",16}}\n}}\n}},\n{{\"Recordlock\",\"0\"}},\n{{\"Files\",{},0,0}}\n}}",
            name, data_page
        )
    }

    fn write_test_object_header(data: &mut [u8], page: u32, length: usize, pages: &[u32]) {
        let base = page as usize * TEST_PAGE;
        data[base] = 0x1C;
        data[base + 1] = 0xFD;
        data[base + 16..base + 24].copy_from_slice(&(length as u64).to_le_bytes());
        for (i, p) in pages.iter().enumerate() {
            let o = base + 24 + i * 4;
            data[o..o + 4].copy_from_slice(&p.to_le_bytes());
        }
    }

    /// Minimal valid `1Cv8.1CD` (4096-byte pages) with one empty data object
    /// per table name.
    fn build_test_file(table_names: &[&str]) -> Vec<u8> {
        const PAGE: usize = TEST_PAGE;
        let mut next = 3u32; // 0 header, 1 unused, 2 root object header
        let data_pages: Vec<u32> = (0..table_names.len())
            .map(|_| {
                let p = next;
                next += 1;
                p
            })
            .collect();
        let descriptions: Vec<String> = table_names
            .iter()
            .zip(&data_pages)
            .map(|(name, &page)| describe_test_table(name, page))
            .collect();

        let dir_len = 36 + descriptions.len() * 4;
        let dir_chunks = dir_len.div_ceil(250);
        let mut offsets = Vec::new();
        let mut chunk = 1 + dir_chunks;
        for desc in &descriptions {
            offsets.push(chunk as i32);
            chunk += desc.len().div_ceil(250);
        }
        let mut directory = vec![0u8; dir_len];
        directory[32..36].copy_from_slice(&(descriptions.len() as i32).to_le_bytes());
        for (i, off) in offsets.iter().enumerate() {
            directory[36 + i * 4..40 + i * 4].copy_from_slice(&off.to_le_bytes());
        }
        let mut root = vec![0u8; 256]; // chunk 0 unused: directory starts at chunk 1
        root.resize(256 + dir_chunks * 256, 0);
        for c in 0..dir_chunks {
            let base = (1 + c) * 256;
            let next_chunk = if c + 1 < dir_chunks {
                (1 + c + 1) as u32
            } else {
                0
            };
            root[base..base + 4].copy_from_slice(&next_chunk.to_le_bytes());
            let part = &directory[c * 250..((c + 1) * 250).min(directory.len())];
            root[base + 4..base + 6].copy_from_slice(&(part.len() as i16).to_le_bytes());
            root[base + 6..base + 6 + part.len()].copy_from_slice(part);
        }
        for desc in &descriptions {
            let bytes = desc.as_bytes();
            let chunks = bytes.len().div_ceil(250);
            let start_chunk = root.len() / 256;
            root.resize(root.len() + chunks * 256, 0);
            for c in 0..chunks {
                let base = (start_chunk + c) * 256;
                let next_chunk = if c + 1 < chunks {
                    (start_chunk + c + 1) as u32
                } else {
                    0
                };
                root[base..base + 4].copy_from_slice(&next_chunk.to_le_bytes());
                let part = &bytes[c * 250..((c + 1) * 250).min(bytes.len())];
                root[base + 4..base + 6].copy_from_slice(&(part.len() as i16).to_le_bytes());
                root[base + 6..base + 6 + part.len()].copy_from_slice(part);
            }
        }
        let root_pages_count = root.len().div_ceil(PAGE);
        let root_data_pages: Vec<u32> = (0..root_pages_count).map(|i| next + i as u32).collect();
        next += root_pages_count as u32;
        let total = next as usize;
        let mut data = vec![0u8; total * PAGE];
        data[0..8].copy_from_slice(b"1CDBMSV8");
        data[8..12].copy_from_slice(&[8, 3, 8, 0]);
        data[12..16].copy_from_slice(&(total as u32).to_le_bytes());
        data[20..24].copy_from_slice(&(PAGE as u32).to_le_bytes());
        write_test_object_header(&mut data, 2, root.len(), &root_data_pages);
        for (i, page) in root_data_pages.iter().enumerate() {
            let start = i * PAGE;
            let end = (start + PAGE).min(root.len());
            let base = *page as usize * PAGE;
            data[base..base + end - start].copy_from_slice(&root[start..end]);
        }
        for &page in &data_pages {
            write_test_object_header(&mut data, page, 0, &[]);
        }
        data
    }

    fn open_test_file(table_names: &[&str]) -> Cd1File {
        Cd1File::from_bytes(build_test_file(table_names)).unwrap()
    }

    fn test_table(file: &Cd1File, name: &str) -> Cd1Table {
        file.table(name).unwrap_or_else(|| {
            panic!(
                "table {} in test file (have {:?})",
                name,
                file.tables.iter().map(|t| &t.name).collect::<Vec<_>>()
            )
        })
        .clone()
    }

    fn test_rows(table: &Cd1Table, count: usize, seed: u8) -> Vec<Cd1Row> {
        (0..count)
            .map(|i| {
                let mut bytes = vec![0u8; table.row_length];
                for (j, b) in bytes.iter_mut().enumerate() {
                    *b = seed.wrapping_add((i * 31 + j) as u8);
                }
                Cd1Row { bytes }
            })
            .collect()
    }

    fn row_bytes(rows: &[Cd1Row]) -> Vec<Vec<u8>> {
        rows.iter().map(|r| r.bytes.clone()).collect()
    }

    fn header_free_count(w: &Cd1Writer) -> u32 {
        u32::from_le_bytes(w.bytes()[0x10..0x14].try_into().unwrap())
    }

    fn marked_free_pages(w: &Cd1Writer) -> usize {
        w.bytes()
            .chunks_exact(w.page_size() as usize)
            .filter(|p| p[0] == 0x1C && p[1] == 0xFF)
            .count()
    }

    #[test]
    fn repeated_saves_do_not_grow_the_file() {
        let file = open_test_file(&["_T1"]);
        let table = test_table(&file, "_T1");
        let mut w = Cd1Writer::new(&file);
        w.write_object(table.data_page, &vec![0xABu8; TEST_PAGE * 4 + 17])
            .unwrap();
        let small = vec![0xCDu8; TEST_PAGE + 3];
        w.write_object(table.data_page, &small).unwrap();
        let after_second = w.bytes().len();
        w.write_object(table.data_page, &small).unwrap();
        assert_eq!(after_second, w.bytes().len());
        assert_eq!(w.read_object(table.data_page).unwrap(), small);
    }

    #[test]
    fn reader_still_loads_all_tables_after_reuse() {
        let file = open_test_file(&["_T1", "_T2"]);
        let t1 = test_table(&file, "_T1");
        let t2 = test_table(&file, "_T2");
        let mut w = Cd1Writer::new(&file);
        w.write_object(t1.data_page, &vec![1u8; TEST_PAGE * 2]).unwrap();
        w.write_object(t2.data_page, &vec![2u8; TEST_PAGE * 3]).unwrap();
        w.write_object(t1.data_page, &vec![3u8; 10]).unwrap();
        w.write_object(t2.data_page, &vec![4u8; TEST_PAGE * 4]).unwrap();

        let reloaded = Cd1File::from_bytes(w.bytes().to_vec()).unwrap();
        assert_eq!(reloaded.tables.len(), 2);
        assert!(reloaded.table("_T1").is_some());
        assert!(reloaded.table("_T2").is_some());
        assert_eq!(reloaded.read_object(t1.data_page).unwrap(), vec![3u8; 10]);
        assert_eq!(
            reloaded.read_object(t2.data_page).unwrap(),
            vec![4u8; TEST_PAGE * 4]
        );
    }

    #[test]
    fn shrink_then_grow_reuses_pages() {
        let file = open_test_file(&["_T1", "_T2"]);
        let t1 = test_table(&file, "_T1");
        let t2 = test_table(&file, "_T2");
        let mut w = Cd1Writer::new(&file);
        w.write_object(t1.data_page, &vec![1u8; TEST_PAGE * 5]).unwrap();
        let grown = w.total_pages();
        w.write_object(t1.data_page, &vec![2u8; TEST_PAGE]).unwrap();
        w.write_object(t2.data_page, &vec![3u8; TEST_PAGE * 4]).unwrap();
        assert_eq!(w.total_pages(), grown, "4 freed pages cover the growth");
        assert_eq!(w.read_object(t2.data_page).unwrap(), vec![3u8; TEST_PAGE * 4]);
    }

    #[test]
    fn free_list_persists_across_writer_instances() {
        let file = open_test_file(&["_T1", "_T2"]);
        let t1 = test_table(&file, "_T1");
        let mut w1 = Cd1Writer::new(&file);
        w1.write_object(t1.data_page, &vec![1u8; TEST_PAGE * 4]).unwrap();
        w1.write_object(t1.data_page, &vec![2u8; TEST_PAGE]).unwrap();
        assert_eq!(w1.free_page_count(), 3);

        let reopened = Cd1File::from_bytes(w1.bytes().to_vec()).unwrap();
        let t2 = test_table(&reopened, "_T2");
        let mut w2 = Cd1Writer::new(&reopened);
        assert_eq!(w2.free_page_count(), 3, "free pages recovered from the file");
        let before = w2.total_pages();
        w2.write_object(t2.data_page, &vec![9u8; TEST_PAGE * 3]).unwrap();
        assert_eq!(w2.total_pages(), before, "growth came from the free list");
        assert_eq!(w2.free_page_count(), 0);
    }

    #[test]
    fn mixed_objects_share_the_free_list() {
        let file = open_test_file(&["_T1", "_T2", "_T3"]);
        let (t1, t2, t3) = (
            test_table(&file, "_T1"),
            test_table(&file, "_T2"),
            test_table(&file, "_T3"),
        );
        let mut w = Cd1Writer::new(&file);
        for t in [&t1, &t2, &t3] {
            w.write_object(t.data_page, &vec![7u8; TEST_PAGE * 2]).unwrap();
        }
        let grown = w.total_pages();
        w.write_object(t1.data_page, &vec![1u8; TEST_PAGE]).unwrap();
        w.write_object(t3.data_page, &vec![3u8; TEST_PAGE]).unwrap();
        w.write_object(t2.data_page, &vec![2u8; TEST_PAGE * 4]).unwrap();
        assert_eq!(w.total_pages(), grown);
        assert_eq!(w.read_object(t1.data_page).unwrap(), vec![1u8; TEST_PAGE]);
        assert_eq!(w.read_object(t2.data_page).unwrap(), vec![2u8; TEST_PAGE * 4]);
        assert_eq!(w.read_object(t3.data_page).unwrap(), vec![3u8; TEST_PAGE]);
    }

    #[test]
    fn source_file_is_not_modified() {
        let file = open_test_file(&["_T1"]);
        let table = test_table(&file, "_T1");
        let original = file.read_object(table.data_page).unwrap();
        let mut w = Cd1Writer::new(&file);
        w.write_object(table.data_page, &vec![5u8; TEST_PAGE * 3]).unwrap();
        w.write_object(table.data_page, &vec![6u8; 1]).unwrap();
        assert_eq!(file.read_object(table.data_page).unwrap(), original);
    }

    #[test]
    fn reload_equals_expected_rows_after_shrink_and_grow() {
        let file = open_test_file(&["_T1"]);
        let table = test_table(&file, "_T1");
        let mut w = Cd1Writer::new(&file);
        w.write_table_rows(&table, &test_rows(&table, 20, 1)).unwrap();
        w.write_table_rows(&table, &test_rows(&table, 5, 2)).unwrap();
        let expected = test_rows(&table, 12, 3);
        w.write_table_rows(&table, &expected).unwrap();

        let reloaded = Cd1File::from_bytes(w.bytes().to_vec()).unwrap();
        let table2 = reloaded.table("_T1").unwrap();
        assert_eq!(row_bytes(&reloaded.table_rows(table2).unwrap()), row_bytes(&expected));
    }

    #[test]
    fn header_free_count_matches_marked_pages() {
        let file = open_test_file(&["_T1", "_T2"]);
        let t1 = test_table(&file, "_T1");
        let t2 = test_table(&file, "_T2");
        let mut w = Cd1Writer::new(&file);
        w.write_object(t1.data_page, &vec![1u8; TEST_PAGE * 4]).unwrap();
        w.write_object(t1.data_page, &vec![2u8; TEST_PAGE]).unwrap();
        let count = w.free_page_count();
        assert_eq!(count, 3);
        assert_eq!(marked_free_pages(&w), count);
        assert_eq!(header_free_count(&w) as usize, count);

        w.write_object(t2.data_page, &vec![3u8; TEST_PAGE * 2]).unwrap();
        assert_eq!(w.free_page_count(), 1);
        assert_eq!(marked_free_pages(&w), 1);
        assert_eq!(header_free_count(&w), 1);
    }

    #[test]
    fn shrinking_to_empty_releases_every_page() {
        let file = open_test_file(&["_T1"]);
        let table = test_table(&file, "_T1");
        let mut w = Cd1Writer::new(&file);
        w.write_object(table.data_page, &vec![1u8; TEST_PAGE * 3]).unwrap();
        w.write_object(table.data_page, &[]).unwrap();
        assert!(w.read_object(table.data_page).unwrap().is_empty());
        assert!(w.free_page_count() >= 3);
        assert_eq!(w.free_page_count(), marked_free_pages(&w));
    }

    #[test]
    fn free_list_has_no_duplicate_pages() {
        let file = open_test_file(&["_T1", "_T2"]);
        let t1 = test_table(&file, "_T1");
        let t2 = test_table(&file, "_T2");
        let mut w = Cd1Writer::new(&file);
        w.write_object(t1.data_page, &vec![1u8; TEST_PAGE * 3]).unwrap();
        w.write_object(t2.data_page, &vec![2u8; TEST_PAGE * 3]).unwrap();
        w.write_object(t1.data_page, &vec![3u8; TEST_PAGE]).unwrap();
        w.write_object(t2.data_page, &vec![4u8; TEST_PAGE]).unwrap();
        let mut pages = w.free_pages.clone();
        assert_eq!(pages.len(), 4);
        pages.sort_unstable();
        pages.dedup();
        assert_eq!(pages.len(), 4);
    }

    #[test]
    fn real_infobase_rewrite_is_stable() {
        // Optional: only runs where the demo infobase copy is available.
        let path = std::path::Path::new(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD");
        if !path.exists() {
            return;
        }
        let file = Cd1File::open(path).unwrap();
        let mut w = Cd1Writer::new(&file);
        let initial_free = w.free_page_count();
        assert_eq!(
            initial_free,
            marked_free_pages(&w),
            "the demo base has one marked free page"
        );
        // Smallest non-empty FAT level 0 data object keeps the test quick.
        let target = file
            .tables
            .iter()
            .filter_map(|t| match file.object_index(t.data_page) {
                Ok(idx) if idx.fat_level == 0 && idx.length > 0 => {
                    Some((idx.length, t.clone()))
                }
                _ => None,
            })
            .min_by_key(|(len, _)| *len)
            .map(|(_, t)| t);
        let Some(table) = target else { return };
        let content = w.read_object(table.data_page).unwrap();
        let pages_before = w.total_pages();
        w.write_object(table.data_page, &content).unwrap();
        w.write_object(table.data_page, &content).unwrap();
        assert_eq!(w.total_pages(), pages_before);
        assert_eq!(w.free_page_count(), initial_free);
        let reloaded = Cd1File::from_bytes(w.bytes().to_vec()).unwrap();
        assert_eq!(reloaded.tables.len(), file.tables.len());
        assert_eq!(reloaded.read_object(table.data_page).unwrap(), content);
    }

    // -- creating tables ----------------------------------------------------

    #[test]
    fn create_table_appends_an_empty_table() {
        let file = open_test_file(&["_T1"]);
        let mut w = Cd1Writer::new(&file);
        let created = w.create_table("_NEW").unwrap();
        assert_eq!(created.name, "_NEW");
        assert_eq!(created.row_length, 220);
        assert_ne!(created.data_page, 0);
        assert_ne!(created.blob_page, 0);
        assert_eq!(created.index_page, 0);

        let reloaded = Cd1File::from_bytes(w.bytes().to_vec()).unwrap();
        assert_eq!(reloaded.tables.len(), 2);
        let table = test_table(&reloaded, "_NEW");
        assert!(reloaded.table_rows(&table).unwrap().is_empty());
        assert!(reloaded.table("_T1").is_some());
        assert_eq!(reloaded.read_object(table.data_page).unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn create_table_leaves_existing_tables_unchanged() {
        let file = open_test_file(&["_T1", "_T2"]);
        let (t1, t2) = (test_table(&file, "_T1"), test_table(&file, "_T2"));
        let mut w = Cd1Writer::new(&file);
        w.write_table_rows(&t1, &test_rows(&t1, 7, 1)).unwrap();
        w.write_table_rows(&t2, &test_rows(&t2, 3, 2)).unwrap();
        w.create_table("_NEW").unwrap();

        let reloaded = Cd1File::from_bytes(w.bytes().to_vec()).unwrap();
        let r1 = test_table(&reloaded, "_T1");
        let r2 = test_table(&reloaded, "_T2");
        assert_eq!(reloaded.table_rows(&r1).unwrap().len(), 7);
        assert_eq!(reloaded.table_rows(&r2).unwrap().len(), 3);
        assert_eq!(r1.row_length, t1.row_length);
        assert_eq!(r2.row_length, t2.row_length);
    }

    #[test]
    fn write_row_into_created_table_survives_reload() {
        let file = open_test_file(&["_T1"]);
        let mut w = Cd1Writer::new(&file);
        let table = w.create_table("_NEW").unwrap();
        w.write_row(&table, &[("_VALUE", Cd1Value::Text("hello".into()))])
            .unwrap();
        w.write_row(
            &table,
            &[
                ("_VALUE", Cd1Value::Text("world".into())),
                ("_MARKED", Cd1Value::Bool(true)),
            ],
        )
        .unwrap();

        let reloaded = Cd1File::from_bytes(w.bytes().to_vec()).unwrap();
        let t = test_table(&reloaded, "_NEW");
        let rows = reloaded.table_rows(&t).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            reloaded.value(&t, &rows[0], "_VALUE").unwrap(),
            Cd1Value::Text("hello".into())
        );
        assert_eq!(
            reloaded.value(&t, &rows[1], "_VALUE").unwrap(),
            Cd1Value::Text("world".into())
        );
        assert_eq!(
            reloaded.value(&t, &rows[1], "_MARKED").unwrap(),
            Cd1Value::Bool(true)
        );
    }

    #[test]
    fn create_table_with_schema_uses_custom_fields_and_layout() {
        let file = open_test_file(&["_T1"]);
        let mut w = Cd1Writer::new(&file);
        let specs = vec![
            FieldSpec::new("_PERIOD", FieldType::DateTime, 0, 0),
            FieldSpec::new("_ACTIVE", FieldType::Bool, 0, 0),
            FieldSpec::new("_FLD1RREF", FieldType::Binary, 16, 0),
            FieldSpec::new("_FLD2", FieldType::Numeric, 15, 2),
            FieldSpec::new("_VALUE", FieldType::TextVar, 10, 0).nullable(true),
        ];
        let table = w.create_table_with_schema("_REG", &specs).unwrap();
        assert_eq!(table.name, "_REG");
        assert_eq!(table.fields.len(), 5);
        assert_eq!(table.field("_FLD2").unwrap().ftype, FieldType::Numeric);
        assert!(table.field("_VALUE").unwrap().null_exists);
        // row state byte + DT(7) + L(1) + B(16) + N(15 -> 8) + nullable NVC(10)
        assert_eq!(table.row_length, 1 + 7 + 1 + 16 + 8 + (1 + 10 * 2 + 2));

        w.write_row(
            &table,
            &[
                (
                    "_PERIOD",
                    Cd1Value::DateTime(DateTime {
                        year: 2026,
                        month: 12,
                        day: 17,
                        hour: 10,
                        minute: 20,
                        second: 30,
                    }),
                ),
                ("_ACTIVE", Cd1Value::Bool(true)),
                ("_FLD1RREF", Cd1Value::Binary(vec![7; 16])),
                ("_FLD2", Cd1Value::Number(12.5)),
                ("_VALUE", Cd1Value::Text("ok".into())),
            ],
        )
        .unwrap();

        let reloaded = Cd1File::from_bytes(w.bytes().to_vec()).unwrap();
        let t = test_table(&reloaded, "_REG");
        let rows = reloaded.table_rows(&t).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            reloaded.value(&t, &rows[0], "_FLD2").unwrap(),
            Cd1Value::Number(12.5)
        );
        assert_eq!(
            reloaded.value(&t, &rows[0], "_VALUE").unwrap(),
            Cd1Value::Text("ok".into())
        );
        assert_eq!(
            reloaded.value(&t, &rows[0], "_ACTIVE").unwrap(),
            Cd1Value::Bool(true)
        );
    }

    #[test]
    fn create_table_with_schema_rejects_bad_fields_without_changes() {
        let file = open_test_file(&["_T1"]);
        let mut w = Cd1Writer::new(&file);
        let duplicate = [
            FieldSpec::new("_A", FieldType::Binary, 4, 0),
            FieldSpec::new("_a", FieldType::Bool, 0, 0),
        ];
        assert!(w.create_table_with_schema("_X", &duplicate).is_err());
        assert!(w
            .create_table_with_schema("_X", &[FieldSpec::new("", FieldType::Bool, 0, 0)])
            .is_err());
        assert!(w
            .create_table_with_schema(
                "_X",
                &[FieldSpec::new("bad\"name", FieldType::Bool, 0, 0)]
            )
            .is_err());
        assert_eq!(w.bytes(), &file.all_bytes()[..]);
    }

    #[test]
    fn create_two_tables_with_distinct_objects() {
        let file = open_test_file(&["_T1"]);
        let mut w = Cd1Writer::new(&file);
        let a = w.create_table("_A").unwrap();
        let b = w.create_table("_B").unwrap();
        assert_ne!(a.data_page, b.data_page);
        assert_ne!(a.blob_page, b.blob_page);
        assert_ne!(a.data_page, a.blob_page);

        let reloaded = Cd1File::from_bytes(w.bytes().to_vec()).unwrap();
        assert_eq!(reloaded.tables.len(), 3);
        assert!(reloaded.table_rows(&test_table(&reloaded, "_A")).unwrap().is_empty());
        assert!(reloaded.table_rows(&test_table(&reloaded, "_B")).unwrap().is_empty());
    }

    #[test]
    fn duplicate_table_name_is_rejected_without_changes() {
        let file = open_test_file(&["_T1"]);
        let mut w = Cd1Writer::new(&file);
        let err = w.create_table("_T1").unwrap_err();
        assert!(matches!(err, Cd1Error::BadValue(_)));
        // Matching is case-insensitive, like Cd1File::table.
        assert!(w.create_table("_t1").is_err());
        assert_eq!(w.bytes(), &file.all_bytes()[..]);
    }

    #[test]
    fn invalid_table_names_are_rejected() {
        let file = open_test_file(&["_T1"]);
        let mut w = Cd1Writer::new(&file);
        assert!(w.create_table("").is_err());
        assert!(w.create_table("bad\"name").is_err());
        assert!(w.create_table("bad\nname").is_err());
        assert_eq!(w.bytes(), &file.all_bytes()[..]);
    }

    #[test]
    fn create_table_does_not_touch_the_source_file() {
        let file = open_test_file(&["_T1"]);
        let original = file.all_bytes();
        let tables_before = file.tables.len();
        let mut w = Cd1Writer::new(&file);
        w.create_table("_NEW").unwrap();
        assert_eq!(file.all_bytes(), original);
        assert_eq!(file.tables.len(), tables_before);
    }

    #[test]
    fn header_page_count_is_consistent_after_create_table() {
        let file = open_test_file(&["_T1"]);
        let mut w = Cd1Writer::new(&file);
        w.create_table("_NEW").unwrap();
        let total = w.total_pages();
        let header = u32::from_le_bytes(w.bytes()[0x0C..0x10].try_into().unwrap());
        assert_eq!(header, total);
        assert_eq!(w.bytes().len(), total as usize * w.page_size() as usize);
        // The root object and both new objects are readable from the header.
        let reloaded = Cd1File::from_bytes(w.bytes().to_vec()).unwrap();
        let t = test_table(&reloaded, "_NEW");
        reloaded.read_object(t.data_page).unwrap();
        reloaded.read_object(t.blob_page).unwrap();
    }

    #[test]
    fn create_table_reuses_free_pages() {
        let file = open_test_file(&["_T1"]);
        let table = test_table(&file, "_T1");
        let mut w = Cd1Writer::new(&file);
        w.write_object(table.data_page, &vec![1u8; TEST_PAGE * 4])
            .unwrap();
        w.write_object(table.data_page, &vec![2u8; TEST_PAGE])
            .unwrap();
        assert_eq!(w.free_page_count(), 3);
        let before = w.total_pages();
        w.create_table("_NEW").unwrap();
        assert_eq!(w.total_pages(), before, "new objects came from the free list");
        assert_eq!(w.free_page_count(), 1);
        assert_eq!(marked_free_pages(&w), 1);
        assert_eq!(header_free_count(&w), 1);
    }

    #[test]
    fn real_infobase_create_table_keeps_reader_working() {
        // Optional: only runs where the demo infobase copy is available.
        let path = std::path::Path::new(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD");
        if !path.exists() {
            return;
        }
        let file = Cd1File::open(path).unwrap();
        let before: Vec<String> = file.tables.iter().map(|t| t.name.clone()).collect();
        let mut w = Cd1Writer::new(&file);
        w.create_table("_AGENT_C_NEW_TABLE").unwrap();

        let reloaded = Cd1File::from_bytes(w.bytes().to_vec()).unwrap();
        assert_eq!(reloaded.tables.len(), before.len() + 1);
        for name in &before {
            assert!(reloaded.table(name).is_some(), "table {} disappeared", name);
        }
        let created = test_table(&reloaded, "_AGENT_C_NEW_TABLE");
        assert!(reloaded.table_rows(&created).unwrap().is_empty());
        // Every existing table still loads through the normal reader path.
        for t in &reloaded.tables {
            reloaded.table_rows(t).unwrap();
        }
    }

    // -- adding fields to existing tables -----------------------------------

    #[test]
    fn add_field_appends_and_migrates_existing_rows() {
        let file = open_test_file(&["_T1"]);
        let table = test_table(&file, "_T1");
        let mut w = Cd1Writer::new(&file);
        w.write_row(&table, &[("_NUMBER", Cd1Value::Text("001".into()))])
            .unwrap();
        w.write_row(&table, &[("_NUMBER", Cd1Value::Text("002".into()))])
            .unwrap();

        let updated = w
            .add_field("_T1", FieldSpec::new("_FLAG", FieldType::Bool, 0, 0))
            .unwrap();
        assert_eq!(updated.fields.len(), 3);
        assert_eq!(updated.fields.last().unwrap().name, "_FLAG");
        assert_eq!(updated.field("_FLAG").unwrap().data_offset, table.row_length);
        assert_eq!(updated.row_length, table.row_length + 1);
        // Existing offsets do not move.
        for f in &table.fields {
            assert_eq!(updated.field(&f.name).unwrap().data_offset, f.data_offset);
        }

        let reloaded = Cd1File::from_bytes(w.bytes().to_vec()).unwrap();
        let t = test_table(&reloaded, "_T1");
        assert_eq!(t.row_length, updated.row_length);
        let rows = reloaded.table_rows(&t).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            reloaded.value(&t, &rows[0], "_NUMBER").unwrap(),
            Cd1Value::Text("001".into())
        );
        assert_eq!(
            reloaded.value(&t, &rows[1], "_NUMBER").unwrap(),
            Cd1Value::Text("002".into())
        );
        assert_eq!(
            reloaded.value(&t, &rows[0], "_FLAG").unwrap(),
            Cd1Value::Bool(false)
        );
        // A binary default is the null reference.
        assert_eq!(
            reloaded.value(&t, &rows[0], "_IDRREF").unwrap(),
            Cd1Value::Binary(vec![0; 16])
        );
    }

    #[test]
    fn add_field_defaults_and_new_values() {
        let file = open_test_file(&["_T1"]);
        let table = test_table(&file, "_T1");
        let mut w = Cd1Writer::new(&file);
        w.write_row(&table, &[("_NUMBER", Cd1Value::Text("A".into()))])
            .unwrap();
        let updated = w
            .add_field(
                "_T1",
                FieldSpec::new("_NOTE", FieldType::TextVar, 5, 0).nullable(true),
            )
            .unwrap();
        assert!(updated.field("_NOTE").unwrap().null_exists);
        assert_eq!(updated.field("_NOTE").unwrap().data_length, 1 + 12);
        assert_eq!(updated.row_length, table.row_length + 13);
        // A live row can carry the new field.
        w.write_row(&updated, &[("_NOTE", Cd1Value::Text("hi".into()))])
            .unwrap();

        let reloaded = Cd1File::from_bytes(w.bytes().to_vec()).unwrap();
        let t = test_table(&reloaded, "_T1");
        let rows = reloaded.table_rows(&t).unwrap();
        assert_eq!(rows.len(), 2);
        // Existing row: NULL default, other fields intact.
        assert_eq!(reloaded.value(&t, &rows[0], "_NOTE").unwrap(), Cd1Value::Null);
        assert_eq!(
            reloaded.value(&t, &rows[0], "_NUMBER").unwrap(),
            Cd1Value::Text("A".into())
        );
        assert_eq!(
            reloaded.value(&t, &rows[1], "_NOTE").unwrap(),
            Cd1Value::Text("hi".into())
        );
    }

    #[test]
    fn add_two_fields_sequentially() {
        let file = open_test_file(&["_T1"]);
        let table = test_table(&file, "_T1");
        let mut w = Cd1Writer::new(&file);
        let first = w
            .add_field("_T1", FieldSpec::new("_A", FieldType::Bool, 0, 0))
            .unwrap();
        let second = w
            .add_field("_T1", FieldSpec::new("_B", FieldType::Numeric, 5, 0))
            .unwrap();
        assert_eq!(first.row_length, table.row_length + 1);
        assert_eq!(second.fields.len(), 4);
        assert_eq!(second.field("_A").unwrap().data_offset, table.row_length);
        assert_eq!(second.field("_B").unwrap().data_offset, table.row_length + 1);
        assert_eq!(second.row_length, table.row_length + 1 + 3);

        let reloaded = Cd1File::from_bytes(w.bytes().to_vec()).unwrap();
        let t = test_table(&reloaded, "_T1");
        assert_eq!(t.fields.len(), 4);
        assert_eq!(t.row_length, second.row_length);
    }

    #[test]
    fn add_field_leaves_other_tables_unchanged() {
        let file = open_test_file(&["_T1", "_T2"]);
        let t2 = test_table(&file, "_T2");
        let mut w = Cd1Writer::new(&file);
        w.write_row(&t2, &[("_NUMBER", Cd1Value::Text("keep".into()))])
            .unwrap();
        w.add_field("_T1", FieldSpec::new("_X", FieldType::Bool, 0, 0))
            .unwrap();

        let reloaded = Cd1File::from_bytes(w.bytes().to_vec()).unwrap();
        let r2 = test_table(&reloaded, "_T2");
        assert_eq!(r2.row_length, t2.row_length);
        assert_eq!(
            r2.fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
            vec!["_IDRREF", "_NUMBER"]
        );
        assert_eq!((r2.data_page, r2.blob_page, r2.index_page), (t2.data_page, t2.blob_page, t2.index_page));
        let rows = reloaded.table_rows(&r2).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            reloaded.value(&r2, &rows[0], "_NUMBER").unwrap(),
            Cd1Value::Text("keep".into())
        );
        assert!(test_table(&reloaded, "_T1").field("_X").is_some());
    }

    #[test]
    fn add_field_rejects_duplicate_name() {
        let file = open_test_file(&["_T1"]);
        let mut w = Cd1Writer::new(&file);
        // Field lookup is case-insensitive for duplicates.
        let err = w
            .add_field("_T1", FieldSpec::new("_number", FieldType::Bool, 0, 0))
            .unwrap_err();
        assert!(matches!(err, Cd1Error::BadValue(_)));
        assert!(w
            .add_field("_T1", FieldSpec::new("_NUMBER", FieldType::Bool, 0, 0))
            .is_err());
        assert_eq!(w.bytes(), &file.all_bytes()[..]);
    }

    #[test]
    fn add_field_rejects_invalid_type_and_name() {
        let file = open_test_file(&["_T1"]);
        let mut w = Cd1Writer::new(&file);
        // RV is pinned to bytes 1..17 and cannot be added to existing data.
        let err = w
            .add_field("_T1", FieldSpec::new("_V", FieldType::Version, 0, 0))
            .unwrap_err();
        assert!(matches!(err, Cd1Error::BadValue(_)));
        assert!(w
            .add_field("_T1", FieldSpec::new("", FieldType::Bool, 0, 0))
            .is_err());
        assert!(w
            .add_field("_T1", FieldSpec::new("bad\"name", FieldType::Bool, 0, 0))
            .is_err());
        assert_eq!(w.bytes(), &file.all_bytes()[..]);
    }

    #[test]
    fn add_field_rejects_unknown_table() {
        let file = open_test_file(&["_T1"]);
        let mut w = Cd1Writer::new(&file);
        let err = w
            .add_field("_NOPE", FieldSpec::new("_X", FieldType::Bool, 0, 0))
            .unwrap_err();
        assert!(matches!(err, Cd1Error::BadValue(_)));
        assert_eq!(w.bytes(), &file.all_bytes()[..]);
    }

    #[test]
    fn add_field_does_not_touch_the_source_file() {
        let file = open_test_file(&["_T1"]);
        let original = file.all_bytes();
        let tables_before = file.tables.len();
        let mut w = Cd1Writer::new(&file);
        w.add_field("_T1", FieldSpec::new("_X", FieldType::Bool, 0, 0))
            .unwrap();
        assert_eq!(file.all_bytes(), original);
        assert_eq!(file.tables.len(), tables_before);
    }

    #[test]
    fn add_field_keeps_header_and_object_chains_consistent() {
        let file = open_test_file(&["_T1", "_T2"]);
        let t2 = test_table(&file, "_T2");
        let mut w = Cd1Writer::new(&file);
        w.write_object(t2.data_page, &vec![9u8; TEST_PAGE * 2])
            .unwrap();
        w.write_object(t2.data_page, &vec![8u8; TEST_PAGE])
            .unwrap();
        w.add_field("_T1", FieldSpec::new("_X", FieldType::Bool, 0, 0))
            .unwrap();
        let header = u32::from_le_bytes(w.bytes()[0x0C..0x10].try_into().unwrap());
        assert_eq!(header, w.total_pages());
        assert_eq!(
            w.bytes().len(),
            w.total_pages() as usize * w.page_size() as usize
        );
        assert_eq!(header_free_count(&w), marked_free_pages(&w) as u32);
        assert_eq!(w.free_page_count(), marked_free_pages(&w));
        let reloaded = Cd1File::from_bytes(w.bytes().to_vec()).unwrap();
        for t in &reloaded.tables {
            reloaded.table_rows(t).unwrap();
        }
        assert_eq!(reloaded.read_object(t2.data_page).unwrap(), vec![8u8; TEST_PAGE]);
    }

    #[test]
    fn add_field_keeps_empty_slots_empty() {
        let file = open_test_file(&["_T1"]);
        let table = test_table(&file, "_T1");
        let mut w = Cd1Writer::new(&file);
        for text in ["r0", "r1", "r2"] {
            w.write_row(&table, &[("_NUMBER", Cd1Value::Text(text.into()))])
                .unwrap();
        }
        let mut rows = w.table_rows(&table).unwrap();
        rows[1].bytes.fill(0);
        rows[1].bytes[0] = 1;
        w.write_table_rows(&table, &rows).unwrap();

        w.add_field("_T1", FieldSpec::new("_X", FieldType::Bool, 0, 0))
            .unwrap();
        let reloaded = Cd1File::from_bytes(w.bytes().to_vec()).unwrap();
        let t = test_table(&reloaded, "_T1");
        let rows = reloaded.table_rows(&t).unwrap();
        assert_eq!(rows.len(), 3);
        assert!(rows[1].is_empty());
        assert_eq!(rows[1].bytes.len(), t.row_length);
        assert_eq!(
            reloaded.value(&t, &rows[0], "_NUMBER").unwrap(),
            Cd1Value::Text("r0".into())
        );
        assert_eq!(
            reloaded.value(&t, &rows[2], "_NUMBER").unwrap(),
            Cd1Value::Text("r2".into())
        );
    }

    #[test]
    fn add_field_with_version_field_keeps_fixed_slot() {
        let file = open_test_file(&["_T1"]);
        let mut w = Cd1Writer::new(&file);
        let base = w
            .create_table_with_schema(
                "_DOC",
                &[
                    FieldSpec::new("_IDRREF", FieldType::Binary, 16, 0),
                    FieldSpec::new("_VERSION", FieldType::Version, 0, 0),
                    FieldSpec::new("_MARKED", FieldType::Bool, 0, 0),
                ],
            )
            .unwrap();
        assert_eq!(base.field("_VERSION").unwrap().data_offset, 1);
        assert_eq!(base.field("_IDRREF").unwrap().data_offset, 17);
        assert_eq!(base.row_length, 34);
        w.write_row(
            &base,
            &[
                ("_IDRREF", Cd1Value::Binary(vec![5; 16])),
                ("_MARKED", Cd1Value::Bool(true)),
            ],
        )
        .unwrap();

        let updated = w
            .add_field("_DOC", FieldSpec::new("_POSTED", FieldType::Bool, 0, 0))
            .unwrap();
        assert_eq!(updated.field("_VERSION").unwrap().data_offset, 1);
        assert_eq!(updated.field("_MARKED").unwrap().data_offset, 33);
        assert_eq!(updated.field("_POSTED").unwrap().data_offset, 34);
        assert_eq!(updated.row_length, 35);

        let reloaded = Cd1File::from_bytes(w.bytes().to_vec()).unwrap();
        let t = test_table(&reloaded, "_DOC");
        let rows = reloaded.table_rows(&t).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            reloaded.value(&t, &rows[0], "_MARKED").unwrap(),
            Cd1Value::Bool(true)
        );
        assert_eq!(
            reloaded.value(&t, &rows[0], "_IDRREF").unwrap(),
            Cd1Value::Binary(vec![5; 16])
        );
        assert_eq!(
            reloaded.value(&t, &rows[0], "_POSTED").unwrap(),
            Cd1Value::Bool(false)
        );
    }

    // -- paged reader / page cache ------------------------------------------

    fn unique_temp_path(tag: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        std::env::temp_dir().join(format!(
            "remove1c-cd1-{}-{}-{}.1CD",
            std::process::id(),
            tag,
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn page_cache_evicts_lru_and_keeps_reads_correct() {
        let rows = 300;
        let file = open_test_file(&["_T1"]);
        let table = test_table(&file, "_T1");
        let expected = test_rows(&table, rows, 7);
        let content: Vec<u8> = expected.iter().flat_map(|r| r.bytes.clone()).collect();
        assert!(content.len() > TEST_PAGE * 2);
        let mut w = Cd1Writer::new(&file);
        w.write_object(table.data_page, &content).unwrap();
        assert_eq!(w.read_object(table.data_page).unwrap(), content);

        // Cache budget of exactly two pages forces eviction while reading the
        // multi-page data object.
        let image = w.bytes().to_vec();
        let paged = Cd1File::from_bytes_with_cache_bytes(image.clone(), TEST_PAGE * 2).unwrap();
        let t = test_table(&paged, "_T1");
        let got = paged.table_rows(&t).unwrap();
        assert_eq!(row_bytes(&got), row_bytes(&expected));
        assert!(paged.cached_pages() <= 2);
        assert!(paged.cached_bytes() <= TEST_PAGE * 2);
        assert_eq!(paged.row_count(&t).unwrap(), rows);

        // Streaming visit yields the same rows with a reused buffer.
        let mut visited = Vec::new();
        paged
            .visit_rows(&t, |row| {
                visited.push(row.bytes.clone());
                Ok(())
            })
            .unwrap();
        assert_eq!(visited, row_bytes(&expected));

        // Clearing the cache and re-reading from the in-memory image is exact.
        paged.clear_page_cache();
        assert_eq!(paged.cached_pages(), 0);
        assert_eq!(row_bytes(&paged.table_rows(&t).unwrap()), row_bytes(&expected));

        // LRU order: with a two-page cache, touching page A before loading C
        // must evict B, not A.
        let paged2 = Cd1File::from_bytes_with_cache_bytes(image, TEST_PAGE * 2).unwrap();
        let idx = paged2.object_index(t.data_page).unwrap();
        assert!(idx.pages.len() >= 3);
        let (a, b, c) = (idx.pages[0], idx.pages[1], idx.pages[2]);
        let page_a = paged2.read_page(a).unwrap();
        let _page_b = paged2.read_page(b).unwrap();
        // Touch A again so B becomes the least recently used page.
        let _page_a_again = paged2.read_page(a).unwrap();
        let _page_c = paged2.read_page(c).unwrap();
        assert_eq!(paged2.cached_pages(), 2);
        {
            let cache = paged2.lock_cache();
            assert!(cache.map.contains_key(&a), "recently used page was evicted");
            assert!(!cache.map.contains_key(&b), "least recently used page stayed");
            assert!(cache.map.contains_key(&c));
        }
        // The Arc kept by the caller remains valid after eviction.
        assert_eq!(page_a.len(), TEST_PAGE);
    }

    #[test]
    fn row_and_page_boundaries_are_exact() {
        // Row length 37 does not divide the 4096-byte page size, so rows
        // straddle page boundaries.
        let file = open_test_file(&["_T1"]);
        let table = test_table(&file, "_T1");
        let rows = 450;
        let expected = test_rows(&table, rows, 91);
        let content: Vec<u8> = expected.iter().flat_map(|r| r.bytes.clone()).collect();
        let mut w = Cd1Writer::new(&file);
        w.write_object(table.data_page, &content).unwrap();
        let path = unique_temp_path("bounds");
        w.save(&path).unwrap();
        let opened = Cd1File::open_with_cache_bytes(&path, TEST_PAGE * 3).unwrap();
        let t = test_table(&opened, "_T1");
        assert_eq!(opened.read_object(t.data_page).unwrap(), content);
        assert_eq!(row_bytes(&opened.table_rows(&t).unwrap()), row_bytes(&expected));
        assert_eq!(opened.row_count(&t).unwrap(), rows);
        assert!(opened.cached_pages() <= 3);
        // Truncated/trailing partial rows are ignored, like the old chunker.
        let mut short = content.clone();
        short.extend_from_slice(&[0xAA; 5]);
        let mut w2 = Cd1Writer::new(&opened);
        w2.write_object(t.data_page, &short).unwrap();
        let reloaded = Cd1File::from_bytes(w2.bytes().to_vec()).unwrap();
        let t2 = test_table(&reloaded, "_T1");
        assert_eq!(reloaded.table_rows(&t2).unwrap().len(), rows);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn blob_streaming_matches_vec_read_and_handles_chunk_boundaries() {
        let file = open_test_file(&[]);
        let mut w = Cd1Writer::new(&file);
        let table = w
            .create_table_with_schema(
                "_BLOBS",
                &[
                    FieldSpec::new("_IDRREF", FieldType::Binary, 16, 0),
                    FieldSpec::new("_DATA", FieldType::Integer64, 0, 0),
                    FieldSpec::new("_NOTE", FieldType::TextVar, 20, 0),
                ],
            )
            .unwrap();
        let mut row = w
            .write_row(&table, &[("_IDRREF", Cd1Value::Binary(vec![0x5A; 16]))])
            .unwrap();
        let payload: Vec<u8> = (0..20_000).map(|i| (i % 251) as u8).collect();
        w.rewrite_blob_field(&table, &mut row, "_DATA", &payload)
            .unwrap();
        w.write_table_rows(&table, std::slice::from_ref(&row)).unwrap();
        let path = unique_temp_path("blob");
        w.save(&path).unwrap();

        let opened = Cd1File::open_with_cache_bytes(&path, TEST_PAGE * 2).unwrap();
        let t = test_table(&opened, "_BLOBS");
        let rows = opened.table_rows(&t).unwrap();
        assert_eq!(rows.len(), 1);
        let value = opened.value(&t, &rows[0], "_DATA").unwrap();
        let Cd1Value::Blob(blob) = &value else {
            panic!("expected blob value, got {:?}", value);
        };
        assert_eq!(blob.size as usize, payload.len());
        assert_eq!(
            opened.read_blob_data(t.blob_page, blob.chunk, blob.size).unwrap(),
            payload
        );
        assert_eq!(
            opened.resolve_blob(&t, &value).unwrap().unwrap(),
            payload
        );
        let mut streamed = Vec::new();
        let written = opened
            .visit_blob_chunks(t.blob_page, blob.chunk, blob.size, |chunk| {
                streamed.extend_from_slice(chunk);
                Ok(())
            })
            .unwrap();
        assert_eq!(written as usize, payload.len());
        assert_eq!(streamed, payload);
        assert!(opened.cached_pages() <= 2);

        // Truncated blob size returns exactly the requested prefix.
        let prefix_len = payload.len() - 17;
        assert_eq!(
            opened
                .read_blob_data(t.blob_page, blob.chunk, prefix_len as u32)
                .unwrap(),
            payload[..prefix_len]
        );

        // Out-of-range chunk reference is rejected, not panicking.
        assert!(opened.read_blob_data(t.blob_page, u32::MAX / 128, 10).is_err());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn file_backed_reader_matches_in_memory_and_writer_round_trip() {
        let base = open_test_file(&["_T1", "_T2"]);
        let table = test_table(&base, "_T1");
        let expected = test_rows(&table, 260, 33);
        let mut w = Cd1Writer::new(&base);
        w.write_table_rows(&table, &expected).unwrap();
        let path = unique_temp_path("file");
        w.save(&path).unwrap();

        let disk = Cd1File::open_with_cache_bytes(&path, TEST_PAGE * 2).unwrap();
        let memory = Cd1File::from_bytes_with_cache_bytes(w.bytes().to_vec(), TEST_PAGE * 2).unwrap();
        assert_eq!(disk.tables.len(), memory.tables.len());
        for t in &disk.tables {
            let mt = memory.table(&t.name).unwrap();
            assert_eq!(
                row_bytes(&disk.table_rows(t).unwrap()),
                row_bytes(&memory.table_rows(mt).unwrap())
            );
        }
        let dt = disk.table("_T1").unwrap();
        assert_eq!(row_bytes(&disk.table_rows(dt).unwrap()), row_bytes(&expected));

        // A writer cloned from the file-backed reader sees the same bytes.
        let from_disk_writer = Cd1Writer::new(&disk);
        assert_eq!(from_disk_writer.bytes(), w.bytes());
        assert_eq!(from_disk_writer.total_pages(), w.total_pages());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn real_infobase_add_field_keeps_reader_working() {
        // Optional: only runs where the demo infobase copy is available.
        let path = std::path::Path::new(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD");
        if !path.exists() {
            return;
        }
        let file = Cd1File::open(path).unwrap();
        let target = file
            .tables
            .iter()
            .filter_map(|t| match file.object_index(t.data_page) {
                Ok(idx) if idx.fat_level == 0 && idx.length > 0 => {
                    Some((idx.length, t.clone()))
                }
                _ => None,
            })
            .min_by_key(|(len, _)| *len)
            .map(|(_, t)| t);
        let Some(table) = target else { return };
        let old_rows = file.table_rows(&table).unwrap();
        let Some(live) = old_rows.iter().position(|r| !r.is_empty()) else {
            return;
        };
        let mut w = Cd1Writer::new(&file);
        let updated = w
            .add_field(
                &table.name,
                FieldSpec::new("_AGENT_A_EXTRA", FieldType::Bool, 0, 0),
            )
            .unwrap();
        assert_eq!(updated.row_length, table.row_length + 1);

        let reloaded = Cd1File::from_bytes(w.bytes().to_vec()).unwrap();
        assert_eq!(reloaded.tables.len(), file.tables.len());
        for t in &reloaded.tables {
            reloaded.table_rows(t).unwrap();
        }
        let t = reloaded.table(&table.name).unwrap();
        let rows = reloaded.table_rows(t).unwrap();
        assert_eq!(rows.len(), old_rows.len());
        assert_eq!(
            reloaded.value(t, &rows[live], "_AGENT_A_EXTRA").unwrap(),
            Cd1Value::Bool(false)
        );
    }

    #[test]
    fn default_page_cache_follows_storage_settings_and_env() {
        use crate::core::storage::{
            set_storage_settings, storage_settings, StorageSettings, GLOBAL_SETTINGS_TEST_LOCK,
        };
        let _guard = GLOBAL_SETTINGS_TEST_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let previous_settings = storage_settings();
        let previous_env = std::env::var_os(PAGE_CACHE_ENV);
        std::env::remove_var(PAGE_CACHE_ENV);

        let base = open_test_file(&["_T1"]);
        let image = Cd1Writer::new(&base).bytes().to_vec();
        let path = unique_temp_path("cache-default");
        let mut writer = Cd1Writer::new(&base);
        writer.save(&path).unwrap();
        let mib = 1024 * 1024usize;

        // Without env override the default comes from storage settings.
        let settings = StorageSettings {
            page_cache_mb: 5,
            cache_dir: previous_settings.cache_dir.clone(),
            ..StorageSettings::default()
        };
        set_storage_settings(settings.clone());
        let opened = Cd1File::open(&path).unwrap();
        assert_eq!(opened.cache_capacity_bytes(), 5 * mib);
        let from_bytes = Cd1File::from_bytes(image.clone()).unwrap();
        assert_eq!(from_bytes.cache_capacity_bytes(), 5 * mib);

        // Explicit budgets always take precedence (never rounded to settings).
        let explicit = Cd1File::open_with_cache_bytes(&path, TEST_PAGE * 2).unwrap();
        assert_eq!(explicit.cache_capacity_bytes(), TEST_PAGE * 2);
        let explicit_mem =
            Cd1File::from_bytes_with_cache_bytes(image.clone(), TEST_PAGE * 3).unwrap();
        assert_eq!(explicit_mem.cache_capacity_bytes(), TEST_PAGE * 3);

        // Env override still works, including m/mb suffixes, and wins over
        // programmatic settings just like StorageSettings env precedence.
        std::env::set_var(PAGE_CACHE_ENV, "3mb");
        assert_eq!(Cd1File::open(&path).unwrap().cache_capacity_bytes(), 3 * mib);
        assert_eq!(
            Cd1File::from_bytes(image.clone())
                .unwrap()
                .cache_capacity_bytes(),
            3 * mib
        );

        // Zero disables the cache logically but keeps room for one page.
        std::env::set_var(PAGE_CACHE_ENV, "0");
        let zero = Cd1File::open(&path).unwrap();
        assert_eq!(zero.cache_capacity_bytes(), zero.page_size as usize);

        // Invalid or blank env values fall back to storage settings.
        std::env::set_var(PAGE_CACHE_ENV, "oops");
        set_storage_settings(StorageSettings {
            page_cache_mb: 2,
            ..settings
        });
        assert_eq!(Cd1File::open(&path).unwrap().cache_capacity_bytes(), 2 * mib);
        std::env::set_var(PAGE_CACHE_ENV, "   ");
        assert_eq!(Cd1File::open(&path).unwrap().cache_capacity_bytes(), 2 * mib);

        match previous_env {
            Some(v) => std::env::set_var(PAGE_CACHE_ENV, v),
            None => std::env::remove_var(PAGE_CACHE_ENV),
        }
        set_storage_settings(previous_settings);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn page_cache_budget_respects_disk_mode_memory_limits_and_pressure() {
        use crate::core::storage::{
            set_storage_settings, storage_settings, MemoryPressure, StorageMode, StorageSettings,
            GLOBAL_SETTINGS_TEST_LOCK,
        };
        let _guard = GLOBAL_SETTINGS_TEST_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let previous_settings = storage_settings();
        let previous_env = std::env::var_os(PAGE_CACHE_ENV);
        std::env::remove_var(PAGE_CACHE_ENV);

        let rows = 300;
        let file = open_test_file(&["_T1"]);
        let table = test_table(&file, "_T1");
        let expected = test_rows(&table, rows, 7);
        let content: Vec<u8> = expected.iter().flat_map(|r| r.bytes.clone()).collect();
        assert!(content.len() > TEST_PAGE * 2);
        let mut w = Cd1Writer::new(&file);
        w.write_object(table.data_page, &content).unwrap();
        let image = w.bytes().to_vec();
        let mib = 1024 * 1024usize;

        // Disk mode caps the page cache at 8 MiB even if 64 MiB is configured.
        let mut settings = StorageSettings {
            mode: StorageMode::Disk,
            page_cache_mb: 64,
            cache_dir: previous_settings.cache_dir.clone(),
            ..StorageSettings::default()
        };
        set_storage_settings(settings.clone());
        let opened = Cd1File::from_bytes(image.clone()).unwrap();
        assert_eq!(
            opened.cache_capacity_bytes(),
            crate::core::storage::DISK_MODE_PAGE_CACHE_CAP_MB as usize * mib
        );
        assert_eq!(opened.memory_pressure(), MemoryPressure::Ok);

        // A 100 MiB limit derives a 3 MiB page-cache cap (L/32).
        settings.mode = StorageMode::Auto;
        settings.memory_limit_mb = 100;
        set_storage_settings(settings);
        let limited = Cd1File::from_bytes(image.clone()).unwrap();
        assert_eq!(limited.cache_capacity_bytes(), 3 * mib);

        // Soft/hard limit below actual RSS: budget is 1 MiB and each miss under
        // pressure clears cached pages, leaving at most the current page.
        let pressure_settings = StorageSettings {
            mode: StorageMode::Hybrid,
            memory_limit_mb: 1,
            memory_hard_limit_mb: 1,
            page_cache_mb: 10,
            cache_dir: previous_settings.cache_dir.clone(),
            ..StorageSettings::default()
        };
        set_storage_settings(pressure_settings);
        let pressured = Cd1File::from_bytes(image.clone()).unwrap();
        assert_eq!(pressured.cache_capacity_bytes(), mib);
        assert_ne!(pressured.memory_pressure(), MemoryPressure::Ok);
        let t = test_table(&pressured, "_T1");
        let got = pressured.table_rows(&t).unwrap();
        assert_eq!(row_bytes(&got), row_bytes(&expected));
        assert!(
            pressured.cached_pages() <= 1,
            "pressure should bound page cache to one page, got {}",
            pressured.cached_pages()
        );
        assert_eq!(pressured.row_count(&t).unwrap(), rows);
        let _ = pressured.apply_memory_pressure();

        // Explicit budgets are isolated from global settings/pressure.
        let explicit = Cd1File::from_bytes_with_cache_bytes(image, TEST_PAGE * 2).unwrap();
        assert_eq!(explicit.memory_pressure(), MemoryPressure::Ok);
        assert_eq!(explicit.cache_capacity_bytes(), TEST_PAGE * 2);

        match previous_env {
            Some(v) => std::env::set_var(PAGE_CACHE_ENV, v),
            None => std::env::remove_var(PAGE_CACHE_ENV),
        }
        set_storage_settings(previous_settings);
    }
}
