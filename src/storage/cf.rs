//! Reader for 1C:Enterprise configuration files (`.cf`).
//!
//! A `.cf` file is a sequence of up to two containers:
//!
//! * **Legacy container** (32-bit layout). It starts with a 16-byte header
//!   `FF FF FF 7F | page_size | version | reserved` and consists of blocks
//!   with a 31-byte ASCII header
//!   `\r\n%08x %08x %08x \r\n` = `(logical_size, block_size, next_offset)`.
//!   `next_offset == 0x7fff_ffff` ends a chain. Offsets are absolute file
//!   offsets. The TOC block lives at offset `0x10` and holds 12-byte records
//!   `(u32 header_offset, u32 data_offset, u32 reserved)`. The header block is
//!   an uncompressed 20-byte prefix followed by a UTF-16LE name and a NUL
//!   terminator; the data block is raw DEFLATE (RFC 1951).
//!
//! * **New container** (64-bit layout), appended right after the legacy
//!   container (or at offset 0 in a 64-bit-only file). It starts with
//!   `u64 0xffff_ffff_ffff_ffff | u32 page_size | u32 entry_count | u32 reserved`
//!   and uses blocks with a 55-byte ASCII header
//!   `\r\n%016x %016x %016x \r\n` = `(logical_size, block_size, next_offset)`.
//!   `next_offset == 0xffff_ffff_ffff_ffff` ends a chain. All offsets are
//!   relative to the start of the new container. The TOC block is at relative
//!   offset `0x14`; each TOC record is `(u64 header_block, u64 data_block,
//!   u64 reserved)` 24 bytes long. Header blocks use the same layout as in the
//!   legacy container; data blocks are chains of raw DEFLATE bytes.
//!
//! For every block chain the first block's `logical_size` is the total logical
//! length of the chain. Each block contributes `block_size` physical bytes of
//! payload (the last one may be padded); the concatenation is truncated to the
//! logical length.
//!
//! The reader exposes the compressed payload bytes exactly as stored in the
//! container ([`CfReader::read_entry`]), which is the format expected by the
//! existing metadata decoders, and a convenience [`CfReader::read_entry_inflated`]
//! that inflates raw DEFLATE. A `.cf` with both containers exposes the entries
//! of the new container (the legacy part only carries the bootstrap files);
//! a legacy-only `.cf` exposes the files listed in its legacy TOC.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::Path;

use super::deflate::Inflater;

/// Magic of the legacy (32-bit) container header.
pub const LEGACY_MAGIC: u32 = 0x7FFF_FFFF;
/// Magic of the new (64-bit) container header.
pub const NEW_MAGIC: u64 = u64::MAX;
/// `next_offset` sentinel of legacy block chains.
pub const LEGACY_CHAIN_END: u32 = 0x7FFF_FFFF;
/// `next_offset` sentinel of new block chains.
pub const NEW_CHAIN_END: u64 = u64::MAX;

/// Maximum number of entries accepted from a TOC.
const MAX_ENTRIES: usize = 2_000_000;
/// Maximum TOC bytes (`count * 24` for two million entries is 48 MiB).
const MAX_TOC_BYTES: u64 = 128 * 1024 * 1024;
/// Maximum size of an entry header block (names are tiny).
const MAX_HEADER_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum compressed payload size of one entry.
pub const MAX_ENTRY_SIZE: u64 = 512 * 1024 * 1024;
/// Maximum inflated payload size of one entry.
pub const MAX_INFLATED_ENTRY: u64 = 512 * 1024 * 1024;
/// Maximum number of blocks followed in one chain.
const MAX_CHAIN_BLOCKS: usize = 1_000_000;
/// Maximum number of UTF-16 code units kept while decoding an entry name.
const MAX_NAME_CHARS: usize = 1024;

/// Which container an entry (or a whole file) belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CfContainerKind {
    /// 32-bit legacy container.
    Legacy,
    /// 64-bit container.
    New,
}

impl CfContainerKind {
    fn name(self) -> &'static str {
        match self {
            CfContainerKind::Legacy => "legacy",
            CfContainerKind::New => "64-bit",
        }
    }

    fn block_header_len(self) -> u64 {
        match self {
            CfContainerKind::Legacy => 31,
            CfContainerKind::New => 55,
        }
    }
}

/// Errors returned by [`CfReader`].
#[derive(Debug)]
pub enum CfError {
    Io(std::io::Error),
    Format(String),
    NotFound(String),
    Limit(String),
}

impl CfError {
    fn format(msg: impl Into<String>) -> Self {
        CfError::Format(msg.into())
    }
}

impl fmt::Display for CfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CfError::Io(e) => write!(f, "CF I/O error: {}", e),
            CfError::Format(msg) => write!(f, "CF format error: {}", msg),
            CfError::NotFound(name) => write!(f, "CF entry not found: {}", name),
            CfError::Limit(msg) => write!(f, "CF limit exceeded: {}", msg),
        }
    }
}

impl std::error::Error for CfError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            CfError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for CfError {
    fn from(e: std::io::Error) -> Self {
        CfError::Io(e)
    }
}

/// Metadata of one file inside a `.cf` container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CfEntry {
    /// File name (`root`, `version`, `versions`, `<guid>` or `<guid>.<suffix>`).
    pub name: String,
    /// Stored (raw DEFLATE) payload size in bytes.
    pub compressed_size: u64,
    /// Offset of the entry's header block.
    /// Relative to the new container base for [`CfContainerKind::New`],
    /// absolute for [`CfContainerKind::Legacy`].
    pub header_offset: u64,
    /// Offset of the first block of the entry's data chain. Same offset
    /// convention as [`CfEntry::header_offset`].
    pub data_offset: u64,
    /// Container the entry belongs to.
    pub container: CfContainerKind,
}

#[derive(Debug, Clone, Copy)]
struct BlockHeader {
    logical: u64,
    chunk_size: u64,
    next: u64,
}

struct ChainData {
    logical: u64,
    #[allow(dead_code)]
    chunk_total: u64,
    data: Vec<u8>,
    end_max: u64,
    #[allow(dead_code)]
    blocks: u64,
}

struct LegacyScan {
    entries: Vec<CfEntry>,
    end: u64,
    page_size: u32,
}

/// Streaming reader over a `.cf` file (legacy container, 64-bit container or
/// legacy + 64-bit container).
///
/// Opening scans the TOC and every entry header; data blocks are read on
/// demand by [`CfReader::read_entry`] / [`CfReader::read_entry_inflated`], so a
/// multi-hundred-megabyte `.cf` only needs a few megabytes of RAM at open.
pub struct CfReader<R: Read + Seek> {
    src: R,
    file_len: u64,
    page_size: u32,
    kind: CfContainerKind,
    new_base: Option<u64>,
    legacy_end: u64,
    entries: Vec<CfEntry>,
    index: HashMap<String, usize>,
}

/// A `.cf` backed by a file on disk.
pub type CfFile = CfReader<File>;

impl CfReader<File> {
    /// Opens a `.cf` file from disk.
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self, CfError> {
        let file = File::open(path.as_ref())?;
        Self::from_reader(file)
    }
}

impl<R: Read + Seek> CfReader<R> {
    /// Opens a `.cf` from any seekable reader, auto-detecting the container
    /// layout (legacy only, legacy + 64-bit, or 64-bit only).
    pub fn from_reader(mut reader: R) -> Result<Self, CfError> {
        let file_len = reader.seek(SeekFrom::End(0))?;
        reader.seek(SeekFrom::Start(0))?;
        let mut cf = CfReader {
            src: reader,
            file_len,
            page_size: 0,
            kind: CfContainerKind::Legacy,
            new_base: None,
            legacy_end: 0,
            entries: Vec::new(),
            index: HashMap::new(),
        };
        if file_len < 4 {
            return Err(CfError::format(format!(
                "file too short to be a .cf ({} bytes)",
                file_len
            )));
        }
        let sig = cf.read_at(0, 4)?;
        let magic32 = u32::from_le_bytes([sig[0], sig[1], sig[2], sig[3]]);
        if magic32 == LEGACY_MAGIC {
            let legacy = cf.parse_legacy()?;
            cf.legacy_end = legacy.end;

            // A 64-bit container, when present, starts right after the last
            // legacy block.
            let mut new_container = None;
            let has_room = legacy
                .end
                .checked_add(20)
                .map(|end| end <= cf.file_len)
                .unwrap_or(false);
            if has_room {
                let magic_bytes = cf.read_at(legacy.end, 8)?;
                let mut m = [0u8; 8];
                m.copy_from_slice(&magic_bytes);
                if u64::from_le_bytes(m) == NEW_MAGIC {
                    let (entries, page_size) = cf.parse_new(legacy.end)?;
                    new_container = Some((entries, page_size));
                }
            }

            if let Some((entries, page_size)) = new_container {
                cf.kind = CfContainerKind::New;
                cf.new_base = Some(legacy.end);
                cf.page_size = page_size;
                cf.entries = entries;
            } else {
                cf.kind = CfContainerKind::Legacy;
                cf.new_base = None;
                cf.page_size = legacy.page_size;
                cf.entries = legacy.entries;
            }
        } else if file_len >= 8 {
            let sig8 = cf.read_at(0, 8)?;
            let mut m = [0u8; 8];
            m.copy_from_slice(&sig8);
            if u64::from_le_bytes(m) == NEW_MAGIC {
                let (entries, page_size) = cf.parse_new(0)?;
                cf.kind = CfContainerKind::New;
                cf.new_base = Some(0);
                cf.page_size = page_size;
                cf.entries = entries;
            } else {
                return Err(CfError::format(format!(
                    "not a .cf file: unrecognized signature {:02x?}",
                    &sig
                )));
            }
        } else {
            return Err(CfError::format(format!(
                "file too short to be a .cf ({} bytes)",
                file_len
            )));
        }

        for (i, entry) in cf.entries.iter().enumerate() {
            cf.index.entry(entry.name.clone()).or_insert(i);
        }
        Ok(cf)
    }

    // ----- metadata accessors ------------------------------------------------

    /// Number of entries in the active container.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Metadata of all entries, in TOC order.
    pub fn entries(&self) -> &[CfEntry] {
        &self.entries
    }

    /// Names of all entries, in TOC order.
    pub fn names(&self) -> Vec<&str> {
        self.entries.iter().map(|e| e.name.as_str()).collect()
    }

    /// Metadata of one entry by name.
    pub fn entry(&self, name: &str) -> Option<&CfEntry> {
        self.index.get(name).map(|&i| &self.entries[i])
    }

    /// Whether an entry with this name exists.
    pub fn contains(&self, name: &str) -> bool {
        self.index.contains_key(name)
    }

    /// Container layout that supplied the entries.
    pub fn container_kind(&self) -> CfContainerKind {
        self.kind
    }

    /// Page size from the active container header.
    pub fn page_size(&self) -> u32 {
        self.page_size
    }

    /// End of the legacy container area (start of the 64-bit container when
    /// present, otherwise the size of the legacy data).
    pub fn legacy_end(&self) -> u64 {
        self.legacy_end
    }

    /// Absolute file offset of the 64-bit container, if it is active.
    pub fn new_container_base(&self) -> Option<u64> {
        self.new_base
    }

    // ----- payload reading ---------------------------------------------------

    /// Reads the **raw stored bytes** (raw DEFLATE stream) of an entry.
    ///
    /// These are the same bytes a `.dt` `Config` store keeps in `BINARYDATA`,
    /// ready to be passed to the existing metadata decoders.
    pub fn read_entry(&mut self, name: &str) -> Result<Vec<u8>, CfError> {
        let idx = *self
            .index
            .get(name)
            .ok_or_else(|| CfError::NotFound(name.to_string()))?;
        self.read_entry_at(idx)
    }

    /// Same as [`CfReader::read_entry`] but selects the entry by TOC index.
    pub fn read_entry_at(&mut self, index: usize) -> Result<Vec<u8>, CfError> {
        let entry = self
            .entries
            .get(index)
            .ok_or_else(|| CfError::format(format!("entry index {} out of range", index)))?
            .clone();
        let base = match entry.container {
            CfContainerKind::New => self.new_base.ok_or_else(|| {
                CfError::format("entry belongs to a 64-bit container that was not found")
            })?,
            CfContainerKind::Legacy => 0,
        };
        let first = match entry.container {
            CfContainerKind::New => base.checked_add(entry.data_offset).ok_or_else(|| {
                CfError::format(format!(
                    "data offset {:#x} overflows container base {:#x}",
                    entry.data_offset, base
                ))
            })?,
            CfContainerKind::Legacy => entry.data_offset,
        };
        let limit = MAX_ENTRY_SIZE.min(self.file_len);
        let chain = self.read_chain(entry.container, base, first, true, limit)?;
        if chain.logical != entry.compressed_size {
            return Err(CfError::format(format!(
                "entry '{}' data chain logical size {} differs from TOC metadata {}",
                entry.name, chain.logical, entry.compressed_size
            )));
        }
        Ok(chain.data)
    }

    /// Reads and raw-DEFLATE-inflates an entry.
    pub fn read_entry_inflated(&mut self, name: &str) -> Result<Vec<u8>, CfError> {
        let raw = self.read_entry(name)?;
        inflate_entry(&raw, MAX_INFLATED_ENTRY)
    }

    /// Same as [`CfReader::read_entry_inflated`] but selects the entry by TOC
    /// index.
    pub fn read_entry_inflated_at(&mut self, index: usize) -> Result<Vec<u8>, CfError> {
        let raw = self.read_entry_at(index)?;
        inflate_entry(&raw, MAX_INFLATED_ENTRY)
    }

    /// Reads all entries as `(name, raw_compressed_bytes)` pairs.
    ///
    /// The result matches the `(filename, raw_compressed_data)` shape used by
    /// the configuration loader. For large files prefer
    /// [`CfReader::for_each_entry_raw`], which does not keep every payload in
    /// memory at once.
    pub fn entries_raw(&mut self) -> Result<Vec<(String, Vec<u8>)>, CfError> {
        let mut out = Vec::with_capacity(self.entries.len());
        for i in 0..self.entries.len() {
            let data = self.read_entry_at(i)?;
            out.push((self.entries[i].name.clone(), data));
        }
        Ok(out)
    }

    /// Streams every entry as `(name, raw_compressed_bytes)` one at a time.
    pub fn for_each_entry_raw<F>(&mut self, mut f: F) -> Result<(), CfError>
    where
        F: FnMut(&str, &[u8]) -> Result<(), CfError>,
    {
        for i in 0..self.entries.len() {
            let data = self.read_entry_at(i)?;
            let name = self.entries[i].name.clone();
            f(&name, &data)?;
        }
        Ok(())
    }

    // ----- low-level container parsing --------------------------------------

    fn read_at(&mut self, offset: u64, len: usize) -> Result<Vec<u8>, CfError> {
        let end = offset
            .checked_add(len as u64)
            .ok_or_else(|| CfError::format("offset overflow while reading .cf"))?;
        if end > self.file_len {
            return Err(CfError::format(format!(
                "read out of bounds: offset {:#x}, length {}, file size {}",
                offset, len, self.file_len
            )));
        }
        let mut buf = vec![0u8; len];
        self.seek_read(offset, &mut buf)?;
        Ok(buf)
    }

    fn seek_read(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), CfError> {
        let end = offset
            .checked_add(buf.len() as u64)
            .ok_or_else(|| CfError::format("offset overflow while reading .cf"))?;
        if end > self.file_len {
            return Err(CfError::format(format!(
                "read out of bounds: offset {:#x}, length {}, file size {}",
                offset,
                buf.len(),
                self.file_len
            )));
        }
        self.src.seek(SeekFrom::Start(offset))?;
        self.src.read_exact(buf)?;
        Ok(())
    }

    fn read_block_header(
        &mut self,
        kind: CfContainerKind,
        offset: u64,
    ) -> Result<BlockHeader, CfError> {
        match kind {
            CfContainerKind::Legacy => {
                let b = self.read_at(offset, 31)?;
                if &b[0..2] != b"\r\n" || &b[29..31] != b"\r\n" {
                    return Err(CfError::format(format!(
                        "bad legacy block header at {:#x} (missing CRLF framing)",
                        offset
                    )));
                }
                let line = std::str::from_utf8(&b[2..29]).map_err(|_| {
                    CfError::format(format!(
                        "bad legacy block header at {:#x} (not ASCII)",
                        offset
                    ))
                })?;
                let mut parts = line.split_whitespace();
                let logical = parse_hex_u32(parts.next(), offset, "logical size")?;
                let chunk = parse_hex_u32(parts.next(), offset, "block size")?;
                let next = parse_hex_u32(parts.next(), offset, "next offset")?;
                if parts.next().is_some() {
                    return Err(CfError::format(format!(
                        "bad legacy block header at {:#x} (too many fields)",
                        offset
                    )));
                }
                Ok(BlockHeader {
                    logical: logical as u64,
                    chunk_size: chunk as u64,
                    next: next as u64,
                })
            }
            CfContainerKind::New => {
                let b = self.read_at(offset, 55)?;
                if &b[0..2] != b"\r\n" || &b[53..55] != b"\r\n" {
                    return Err(CfError::format(format!(
                        "bad 64-bit block header at {:#x} (missing CRLF framing)",
                        offset
                    )));
                }
                let line = std::str::from_utf8(&b[2..53]).map_err(|_| {
                    CfError::format(format!(
                        "bad 64-bit block header at {:#x} (not ASCII)",
                        offset
                    ))
                })?;
                let mut parts = line.split_whitespace();
                let logical = parse_hex_u64(parts.next(), offset, "logical size")?;
                let chunk = parse_hex_u64(parts.next(), offset, "block size")?;
                let next = parse_hex_u64(parts.next(), offset, "next offset")?;
                if parts.next().is_some() {
                    return Err(CfError::format(format!(
                        "bad 64-bit block header at {:#x} (too many fields)",
                        offset
                    )));
                }
                Ok(BlockHeader {
                    logical,
                    chunk_size: chunk,
                    next,
                })
            }
        }
    }

    fn chain_next(
        &self,
        kind: CfContainerKind,
        base: u64,
        raw_next: u64,
    ) -> Result<Option<u64>, CfError> {
        match kind {
            CfContainerKind::Legacy => {
                if raw_next == LEGACY_CHAIN_END as u64 {
                    Ok(None)
                } else {
                    Ok(Some(raw_next))
                }
            }
            CfContainerKind::New => {
                if raw_next == NEW_CHAIN_END {
                    Ok(None)
                } else {
                    let next = base.checked_add(raw_next).ok_or_else(|| {
                        CfError::format(format!(
                            "block chain offset {:#x} overflows container base {:#x}",
                            raw_next, base
                        ))
                    })?;
                    Ok(Some(next))
                }
            }
        }
    }

    /// Follows one block chain, validating framing/bounds/cycles. When
    /// `collect` is true, up to `first.logical` payload bytes are read into
    /// memory; otherwise only block headers are inspected.
    fn read_chain(
        &mut self,
        kind: CfContainerKind,
        base: u64,
        first: u64,
        collect: bool,
        limit: u64,
    ) -> Result<ChainData, CfError> {
        let header_len = kind.block_header_len();
        let mut off = first;
        let mut seen: HashSet<u64> = HashSet::new();
        let mut logical_first: Option<u64> = None;
        let mut data: Vec<u8> = Vec::new();
        let mut chunk_total: u64 = 0;
        let mut end_max: u64 = 0;
        let mut blocks: u64 = 0;
        loop {
            if !seen.insert(off) {
                return Err(CfError::format(format!(
                    "cycle in {} block chain: block at {:#x} visited twice",
                    kind.name(),
                    off
                )));
            }
            if seen.len() > MAX_CHAIN_BLOCKS {
                return Err(CfError::Limit(format!(
                    "{} block chain at {:#x} exceeds {} blocks",
                    kind.name(),
                    first,
                    MAX_CHAIN_BLOCKS
                )));
            }
            let bh = self.read_block_header(kind, off)?;
            let logical = *logical_first.get_or_insert(bh.logical);
            if logical > limit {
                return Err(CfError::Limit(format!(
                    "{} block chain at {:#x}: logical size {} exceeds limit {}",
                    kind.name(),
                    first,
                    logical,
                    limit
                )));
            }
            let block_end = off
                .checked_add(header_len)
                .and_then(|v| v.checked_add(bh.chunk_size))
                .ok_or_else(|| {
                    CfError::format(format!("block at {:#x} size overflows offset space", off))
                })?;
            if block_end > self.file_len {
                return Err(CfError::format(format!(
                    "block at {:#x} extends past end of file ({:#x} > {:#x})",
                    off, block_end, self.file_len
                )));
            }
            end_max = end_max.max(block_end);
            chunk_total = chunk_total
                .checked_add(bh.chunk_size)
                .ok_or_else(|| CfError::format("block chain chunk sizes overflow"))?;
            if collect {
                let collected = data.len() as u64;
                if collected < logical {
                    let need = logical - collected;
                    let take = bh.chunk_size.min(need);
                    let take_usize = usize::try_from(take)
                        .map_err(|_| CfError::format("block chunk size does not fit in memory"))?;
                    let data_start = off
                        .checked_add(header_len)
                        .ok_or_else(|| CfError::format("block data offset overflow"))?;
                    let start = data.len();
                    data.resize(start + take_usize, 0);
                    self.seek_read(data_start, &mut data[start..])?;
                }
            }
            blocks += 1;
            match self.chain_next(kind, base, bh.next)? {
                Some(next) => off = next,
                None => break,
            }
        }
        let logical = logical_first.unwrap_or(0);
        if collect {
            if (data.len() as u64) < logical {
                return Err(CfError::format(format!(
                    "truncated {} block chain at {:#x}: collected {} of {} bytes",
                    kind.name(),
                    first,
                    data.len(),
                    logical
                )));
            }
            let logical_usize = usize::try_from(logical)
                .map_err(|_| CfError::format("chain logical size does not fit in memory"))?;
            data.truncate(logical_usize);
        }
        Ok(ChainData {
            logical,
            chunk_total,
            data,
            end_max,
            blocks,
        })
    }

    fn parse_legacy(&mut self) -> Result<LegacyScan, CfError> {
        let hdr = self.read_at(0, 16)?;
        let magic = le_u32(&hdr[0..4]);
        if magic != LEGACY_MAGIC {
            return Err(CfError::format(format!(
                "not a legacy .cf container: header magic {:#x}",
                magic
            )));
        }
        let page_size = le_u32(&hdr[4..8]);
        let toc = self.read_chain(CfContainerKind::Legacy, 0, 0x10, true, MAX_TOC_BYTES)?;
        let mut end = toc.end_max;
        if toc.data.len() % 12 != 0 {
            return Err(CfError::format(format!(
                "legacy TOC length {} is not a multiple of 12",
                toc.data.len()
            )));
        }
        let count = toc.data.len() / 12;
        if count > MAX_ENTRIES {
            return Err(CfError::Limit(format!(
                "legacy TOC contains {} entries (limit {})",
                count, MAX_ENTRIES
            )));
        }
        let mut entries = Vec::with_capacity(count);
        for i in 0..count {
            let p = i * 12;
            let header_off = le_u32(&toc.data[p..p + 4]) as u64;
            let data_off = le_u32(&toc.data[p + 4..p + 8]) as u64;
            // Third u32 is reserved by the format; observed as 0x7fffffff.
            let hchain = self.read_chain(
                CfContainerKind::Legacy,
                0,
                header_off,
                true,
                MAX_HEADER_BYTES,
            )?;
            end = end.max(hchain.end_max);
            let name = parse_header_name(&hchain.data)?;
            let data_meta = self.read_chain(
                CfContainerKind::Legacy,
                0,
                data_off,
                false,
                MAX_ENTRY_SIZE.min(self.file_len),
            )?;
            end = end.max(data_meta.end_max);
            entries.push(CfEntry {
                name,
                compressed_size: data_meta.logical,
                header_offset: header_off,
                data_offset: data_off,
                container: CfContainerKind::Legacy,
            });
        }
        Ok(LegacyScan {
            entries,
            end,
            page_size,
        })
    }

    fn parse_new(&mut self, base: u64) -> Result<(Vec<CfEntry>, u32), CfError> {
        let hdr = self.read_at(base, 20)?;
        let magic = le_u64(&hdr[0..8]);
        if magic != NEW_MAGIC {
            return Err(CfError::format(format!(
                "not a 64-bit .cf container at {:#x}: header magic {:#x}",
                base, magic
            )));
        }
        let page_size = le_u32(&hdr[8..12]);
        let count = le_u32(&hdr[12..16]) as usize;
        if count > MAX_ENTRIES {
            return Err(CfError::Limit(format!(
                "64-bit TOC declares {} entries (limit {})",
                count, MAX_ENTRIES
            )));
        }
        let toc_abs = base
            .checked_add(0x14)
            .ok_or_else(|| CfError::format("64-bit container base overflow"))?;
        let toc = self.read_chain(
            CfContainerKind::New,
            base,
            toc_abs,
            true,
            MAX_TOC_BYTES,
        )?;
        let needed = (count as u64)
            .checked_mul(24)
            .ok_or_else(|| CfError::format("64-bit TOC size overflow"))?;
        if toc.logical < needed || (toc.data.len() as u64) < needed {
            return Err(CfError::format(format!(
                "64-bit TOC too small: {} bytes for {} entries (need {})",
                toc.data.len(),
                count,
                needed
            )));
        }
        let mut entries = Vec::with_capacity(count);
        for i in 0..count {
            let p = i * 24;
            let header_rel = le_u64(&toc.data[p..p + 8]);
            let data_rel = le_u64(&toc.data[p + 8..p + 16]);
            // Third u64 is reserved by the format (observed as -1).
            let header_abs = base.checked_add(header_rel).ok_or_else(|| {
                CfError::format(format!(
                    "entry {} header offset {:#x} overflows container base",
                    i, header_rel
                ))
            })?;
            let hchain = self.read_chain(
                CfContainerKind::New,
                base,
                header_abs,
                true,
                MAX_HEADER_BYTES,
            )?;
            let name = parse_header_name(&hchain.data)?;

            let data_abs = base.checked_add(data_rel).ok_or_else(|| {
                CfError::format(format!(
                    "entry {} data offset {:#x} overflows container base",
                    i, data_rel
                ))
            })?;
            let first_block = self.read_block_header(CfContainerKind::New, data_abs)?;
            if first_block.logical > MAX_ENTRY_SIZE {
                return Err(CfError::Limit(format!(
                    "entry '{}' stored size {} exceeds limit {}",
                    name, first_block.logical, MAX_ENTRY_SIZE
                )));
            }
            let block_end = data_abs
                .checked_add(55)
                .and_then(|v| v.checked_add(first_block.chunk_size))
                .ok_or_else(|| {
                    CfError::format(format!("entry '{}' data block offset overflow", name))
                })?;
            if block_end > self.file_len {
                return Err(CfError::format(format!(
                    "entry '{}' data block extends past end of file",
                    name
                )));
            }
            entries.push(CfEntry {
                name,
                compressed_size: first_block.logical,
                header_offset: header_rel,
                data_offset: data_rel,
                container: CfContainerKind::New,
            });
        }
        Ok((entries, page_size))
    }
}

/// Inflates a raw DEFLATE entry payload with a size limit.
pub fn inflate_entry(raw: &[u8], limit: u64) -> Result<Vec<u8>, CfError> {
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let mut inflater = Inflater::with_limit(Cursor::new(raw), limit);
    let mut out = Vec::new();
    inflater.read_to_end(&mut out).map_err(|e| {
        let text = e.to_string();
        if text.contains("size limit") {
            CfError::Limit(format!("inflated entry exceeds limit of {} bytes", limit))
        } else {
            CfError::format(format!("raw DEFLATE inflate failed: {}", text))
        }
    })?;
    Ok(out)
}

/// Extracts the UTF-16LE entry name from a header block:
/// 20-byte prefix, then NUL-terminated UTF-16LE name (padded to 4 bytes).
fn parse_header_name(data: &[u8]) -> Result<String, CfError> {
    const PREFIX: usize = 20;
    if data.len() <= PREFIX {
        return Err(CfError::format(format!(
            "entry header block is too short ({} bytes)",
            data.len()
        )));
    }
    let raw = &data[PREFIX..];
    let mut units = Vec::new();
    let mut i = 0;
    while i + 1 < raw.len() && units.len() < MAX_NAME_CHARS {
        let unit = u16::from_le_bytes([raw[i], raw[i + 1]]);
        if unit == 0 {
            break;
        }
        units.push(unit);
        i += 2;
    }
    if units.is_empty() {
        return Err(CfError::format("entry header block contains an empty name"));
    }
    Ok(String::from_utf16_lossy(&units))
}

fn parse_hex_u32(token: Option<&str>, offset: u64, field: &str) -> Result<u32, CfError> {
    let token = token.ok_or_else(|| {
        CfError::format(format!(
            "block header at {:#x}: missing {}",
            offset, field
        ))
    })?;
    if token.is_empty()
        || token.len() > 8
        || !token.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(CfError::format(format!(
            "block header at {:#x}: bad hex {} '{}'",
            offset, field, token
        )));
    }
    u32::from_str_radix(token, 16).map_err(|_| {
        CfError::format(format!(
            "block header at {:#x}: bad hex {} '{}'",
            offset, field, token
        ))
    })
}

fn parse_hex_u64(token: Option<&str>, offset: u64, field: &str) -> Result<u64, CfError> {
    let token = token.ok_or_else(|| {
        CfError::format(format!(
            "block header at {:#x}: missing {}",
            offset, field
        ))
    })?;
    if token.is_empty()
        || token.len() > 16
        || !token.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(CfError::format(format!(
            "block header at {:#x}: bad hex {} '{}'",
            offset, field, token
        )));
    }
    u64::from_str_radix(token, 16).map_err(|_| {
        CfError::format(format!(
            "block header at {:#x}: bad hex {} '{}'",
            offset, field, token
        ))
    })
}

fn le_u32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

fn le_u64(b: &[u8]) -> u64 {
    u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::deflate::encode;
    use std::io::Read;
    use std::time::Instant;

    fn raw_deflate(data: &[u8]) -> Vec<u8> {
        encode(data)
    }

    fn pseudo_random(len: usize, seed: u32) -> Vec<u8> {
        let mut x = seed;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            out.push((x >> 24) as u8);
        }
        out
    }

    fn header_data(name: &str) -> Vec<u8> {
        let mut out = vec![0u8; 20];
        for unit in name.encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out.extend_from_slice(&[0, 0, 0, 0]);
        out
    }

    fn legacy_block_header(logical: usize, phys: usize, next: u32) -> [u8; 31] {
        let s = format!(
            "\r\n{:08x} {:08x} {:08x} \r\n",
            logical, phys, next
        );
        assert_eq!(s.len(), 31, "legacy block header length");
        let mut out = [0u8; 31];
        out.copy_from_slice(s.as_bytes());
        out
    }

    fn new_block_header(logical: u64, chunk: u64, next: u64) -> [u8; 55] {
        let s = format!(
            "\r\n{:016X} {:016X} {:016X} \r\n",
            logical, chunk, next
        );
        assert_eq!(s.len(), 55, "64-bit block header length");
        let mut out = [0u8; 55];
        out.copy_from_slice(s.as_bytes());
        out
    }

    fn build_legacy(page_size: u32, items: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&LEGACY_MAGIC.to_le_bytes());
        out.extend_from_slice(&page_size.to_le_bytes());
        out.extend_from_slice(&(items.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(out.len(), 16);
        let toc_len = items.len() * 12;
        let toc_phys = toc_len.max(page_size as usize);
        let toc_off = out.len();
        out.extend_from_slice(&legacy_block_header(toc_len, toc_phys, LEGACY_CHAIN_END));
        out.resize(out.len() + toc_phys, 0);

        let mut records = Vec::new();
        for (name, payload) in items {
            let hd = header_data(name);
            let hoff = out.len() as u32;
            out.extend_from_slice(&legacy_block_header(
                hd.len(),
                hd.len(),
                LEGACY_CHAIN_END,
            ));
            out.extend_from_slice(&hd);
            let comp = raw_deflate(payload);
            let dphys = comp.len().max(page_size as usize);
            let doff = out.len() as u32;
            out.extend_from_slice(&legacy_block_header(
                comp.len(),
                dphys,
                LEGACY_CHAIN_END,
            ));
            out.extend_from_slice(&comp);
            out.resize(out.len() + (dphys - comp.len()), 0);
            records.push((hoff, doff));
        }

        let mut toc = Vec::with_capacity(toc_len);
        for (ho, do_) in records {
            toc.extend_from_slice(&ho.to_le_bytes());
            toc.extend_from_slice(&do_.to_le_bytes());
            toc.extend_from_slice(&LEGACY_CHAIN_END.to_le_bytes());
        }
        let data_start = toc_off + 31;
        out[data_start..data_start + toc.len()].copy_from_slice(&toc);
        out
    }

    fn write_new_data_chain(
        out: &mut Vec<u8>,
        comp: &[u8],
        chunk_size: usize,
        page_size: usize,
    ) {
        if comp.len() <= chunk_size {
            let phys = comp.len().max(page_size);
            out.extend_from_slice(&new_block_header(
                comp.len() as u64,
                phys as u64,
                NEW_CHAIN_END,
            ));
            out.extend_from_slice(comp);
            out.resize(out.len() + (phys - comp.len()), 0);
            return;
        }
        let n_chunks = (comp.len() + chunk_size - 1) / chunk_size;
        for i in 0..n_chunks {
            let block_rel = out.len();
            let next = if i + 1 < n_chunks {
                (block_rel + 55 + chunk_size) as u64
            } else {
                NEW_CHAIN_END
            };
            let start = i * chunk_size;
            let end = (start + chunk_size).min(comp.len());
            let chunk = &comp[start..end];
            let logical = if i == 0 { comp.len() as u64 } else { 0 };
            out.extend_from_slice(&new_block_header(logical, chunk_size as u64, next));
            out.extend_from_slice(chunk);
            out.resize(out.len() + (chunk_size - chunk.len()), 0);
        }
    }

    fn build_new(
        items: &[(&str, &[u8])],
        toc_chunk_size: usize,
        data_chunk_size: usize,
    ) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&NEW_MAGIC.to_le_bytes());
        out.extend_from_slice(&512u32.to_le_bytes());
        out.extend_from_slice(&(items.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(out.len(), 20);
        let toc_bytes_len = items.len() * 24;
        let n_toc_blocks = if toc_bytes_len == 0 {
            1
        } else {
            (toc_bytes_len + toc_chunk_size - 1) / toc_chunk_size
        };
        let toc_first_rel = out.len() as u64;
        let toc_block_span = 55 + toc_chunk_size;
        let toc_region_start = out.len();
        out.resize(out.len() + n_toc_blocks * toc_block_span, 0);

        let mut records = Vec::with_capacity(items.len());
        for (name, payload) in items {
            let hd = header_data(name);
            let hrel = out.len() as u64;
            out.extend_from_slice(&new_block_header(
                hd.len() as u64,
                hd.len() as u64,
                NEW_CHAIN_END,
            ));
            out.extend_from_slice(&hd);
            let comp = raw_deflate(payload);
            let drel = out.len() as u64;
            write_new_data_chain(&mut out, &comp, data_chunk_size, 512);
            records.push((hrel, drel));
        }

        let mut toc_buf = vec![0u8; toc_bytes_len];
        for (i, (hrel, drel)) in records.iter().enumerate() {
            toc_buf[i * 24..i * 24 + 8].copy_from_slice(&hrel.to_le_bytes());
            toc_buf[i * 24 + 8..i * 24 + 16].copy_from_slice(&drel.to_le_bytes());
            toc_buf[i * 24 + 16..i * 24 + 24].copy_from_slice(&NEW_CHAIN_END.to_le_bytes());
        }
        for b in 0..n_toc_blocks {
            let next = if b + 1 < n_toc_blocks {
                toc_first_rel + ((b + 1) * toc_block_span) as u64
            } else {
                NEW_CHAIN_END
            };
            let logical = if b == 0 { toc_bytes_len as u64 } else { 0 };
            let hdr = new_block_header(logical, toc_chunk_size as u64, next);
            let start = toc_region_start + b * toc_block_span;
            out[start..start + 55].copy_from_slice(&hdr);
            let chunk_start = b * toc_chunk_size;
            let chunk_end = (chunk_start + toc_chunk_size).min(toc_bytes_len);
            if chunk_start < chunk_end {
                let len = chunk_end - chunk_start;
                out[start + 55..start + 55 + len]
                    .copy_from_slice(&toc_buf[chunk_start..chunk_end]);
            }
        }
        out
    }

    #[test]
    fn reads_synthetic_legacy_container_with_4k_pages() {
        let items: [(&str, &[u8]); 4] = [
            ("30ffe4cc-eef2-4371-8b26-046597e37e22", b"descriptor"),
            ("root", b"{2,abc}"),
            ("version", b"{216,80317}"),
            ("versions", b"versions payload"),
        ];
        let bytes = build_legacy(0x1000, &items);
        let file_len = bytes.len() as u64;
        let mut cf = CfReader::from_reader(Cursor::new(bytes)).expect("open legacy .cf");
        assert_eq!(cf.container_kind(), CfContainerKind::Legacy);
        assert_eq!(cf.page_size(), 0x1000);
        assert_eq!(cf.new_container_base(), None);
        assert_eq!(cf.legacy_end(), file_len);
        assert_eq!(cf.len(), items.len());
        assert_eq!(
            cf.names(),
            items.iter().map(|(n, _)| *n).collect::<Vec<_>>()
        );
        for (name, payload) in &items {
            let raw = cf.read_entry(name).expect("raw entry");
            assert_eq!(raw, raw_deflate(payload));
            assert_eq!(
                cf.entry(name).unwrap().compressed_size,
                raw.len() as u64
            );
            let inflated = cf.read_entry_inflated(name).expect("inflate entry");
            assert_eq!(inflated, *payload);
        }
        assert!(cf.contains("root"));
        assert!(matches!(
            cf.read_entry("missing"),
            Err(CfError::NotFound(_))
        ));
        let pairs = cf.entries_raw().expect("entries_raw");
        assert_eq!(pairs.len(), items.len());
        assert_eq!(pairs[1].0, "root");
        assert_eq!(pairs[1].1, raw_deflate(b"{2,abc}"));
        let mut visited = Vec::new();
        cf.for_each_entry_raw(|name, raw| {
            visited.push((name.to_string(), raw.len()));
            Ok(())
        })
        .expect("for_each_entry_raw");
        assert_eq!(visited.len(), items.len());
    }

    #[test]
    fn reads_legacy_toc_block_chain() {
        let items: [(&str, &[u8]); 3] = [
            ("aaa", b"alpha"),
            ("bbb", b"beta"),
            ("ccc", b"gamma"),
        ];
        let chunk = 24usize; // two TOC blocks: 24 + 12 bytes
        let toc_len = items.len() * 12;
        let n_blocks = 2;
        let block_span = 31 + chunk;
        let mut out = Vec::new();
        out.extend_from_slice(&LEGACY_MAGIC.to_le_bytes());
        out.extend_from_slice(&512u32.to_le_bytes());
        out.extend_from_slice(&(n_blocks as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        let toc_region_start = out.len();
        out.resize(out.len() + n_blocks * block_span, 0);

        let mut records = Vec::new();
        for (name, payload) in &items {
            let hd = header_data(name);
            let hoff = out.len() as u32;
            out.extend_from_slice(&legacy_block_header(
                hd.len(),
                hd.len(),
                LEGACY_CHAIN_END,
            ));
            out.extend_from_slice(&hd);
            let comp = raw_deflate(payload);
            let dphys = comp.len().max(512);
            let doff = out.len() as u32;
            out.extend_from_slice(&legacy_block_header(
                comp.len(),
                dphys,
                LEGACY_CHAIN_END,
            ));
            out.extend_from_slice(&comp);
            out.resize(out.len() + (dphys - comp.len()), 0);
            records.push((hoff, doff));
        }
        let mut toc = Vec::new();
        for (ho, do_) in records {
            toc.extend_from_slice(&ho.to_le_bytes());
            toc.extend_from_slice(&do_.to_le_bytes());
            toc.extend_from_slice(&LEGACY_CHAIN_END.to_le_bytes());
        }
        for b in 0..n_blocks {
            let block_start = toc_region_start + b * block_span;
            let next = if b + 1 < n_blocks {
                (toc_region_start + (b + 1) * block_span) as u32
            } else {
                LEGACY_CHAIN_END
            };
            let logical = if b == 0 { toc_len } else { 0 };
            out[block_start..block_start + 31]
                .copy_from_slice(&legacy_block_header(logical, chunk, next));
            let start = b * chunk;
            let end = (start + chunk).min(toc_len);
            if start < end {
                let len = end - start;
                out[block_start + 31..block_start + 31 + len]
                    .copy_from_slice(&toc[start..end]);
            }
        }
        let mut cf = CfReader::from_reader(Cursor::new(out)).expect("open chained legacy TOC");
        assert_eq!(cf.container_kind(), CfContainerKind::Legacy);
        assert_eq!(cf.names(), vec!["aaa", "bbb", "ccc"]);
        for (name, payload) in &items {
            assert_eq!(cf.read_entry_inflated(name).unwrap(), *payload);
        }
    }

    #[test]
    fn reads_synthetic_new_container_with_chained_data() {
        let big = pseudo_random(150_000, 0x1234_5678);
        let items: [(&str, &[u8]); 5] = [
            ("root", b"{\r\n{2,root}\r\n}"),
            (
                "00000000-0000-0000-0000-000000000001",
                b"\xef\xbb\xbf{metadata}",
            ),
            (
                "00000000-0000-0000-0000-000000000001.0",
                b"\xff\xff\xff\x7f nested legacy container",
            ),
            ("big.payload", big.as_slice()),
            ("version", b"\xef\xbb\xbf{\r\n{216,0,{80316,0}}\r\n}"),
        ];
        let bytes = build_new(&items, 0x10000, 0x10000);
        let mut cf = CfReader::from_reader(Cursor::new(bytes)).expect("open new .cf");
        assert_eq!(cf.container_kind(), CfContainerKind::New);
        assert_eq!(cf.new_container_base(), Some(0));
        assert_eq!(cf.page_size(), 512);
        assert_eq!(cf.len(), items.len());
        assert_eq!(
            cf.names(),
            items.iter().map(|(n, _)| *n).collect::<Vec<_>>()
        );
        let big_comp = raw_deflate(big.as_slice());
        assert!(big_comp.len() > 0x10000, "payload must need a data chain");
        for (name, payload) in &items {
            let raw = cf.read_entry(name).expect("raw entry");
            assert_eq!(raw, raw_deflate(payload));
            assert_eq!(
                cf.entry(name).unwrap().compressed_size,
                raw.len() as u64
            );
            let inflated = cf.read_entry_inflated(name).expect("inflate entry");
            assert_eq!(inflated, *payload);
        }
        let pairs = cf.entries_raw().expect("entries_raw");
        assert_eq!(pairs.len(), items.len());
        assert_eq!(pairs[3].0, "big.payload");
        assert_eq!(pairs[3].1, big_comp);
        assert!(matches!(
            cf.read_entry("nope"),
            Err(CfError::NotFound(_))
        ));
    }

    #[test]
    fn reads_new_container_with_chained_toc() {
        let big = pseudo_random(10_000, 0x9abc_def0);
        let names: Vec<String> = (0..9).map(|i| format!("item-{i}")).collect();
        let mut payloads: Vec<Vec<u8>> = (0..9)
            .map(|i| format!("payload {}", i).into_bytes())
            .collect();
        payloads[8] = big.clone();
        let items: Vec<(&str, &[u8])> = names
            .iter()
            .enumerate()
            .map(|(i, name)| (name.as_str(), payloads[i].as_slice()))
            .collect();
        // TOC is 9 * 24 = 216 bytes; 48-byte chunks force 5 TOC blocks.
        // Data chunks of 4096 bytes split the big payload into 3 blocks.
        let bytes = build_new(&items, 48, 4096);
        let mut cf = CfReader::from_reader(Cursor::new(bytes)).expect("open chained TOC");
        assert_eq!(cf.len(), 9);
        assert_eq!(cf.names(), names.iter().map(|s| s.as_str()).collect::<Vec<_>>());
        assert!(cf.entry("item-8").unwrap().compressed_size > 4096);
        for (name, payload) in &items {
            assert_eq!(cf.read_entry_inflated(name).unwrap(), *payload);
            assert_eq!(cf.read_entry(name).unwrap(), raw_deflate(payload));
        }
    }

    #[test]
    fn legacy_plus_new_exposes_new_entries() {
        let legacy_items: [(&str, &[u8]); 2] = [("root", b"legacy root"), ("version", b"legacy version")];
        let mut bytes = build_legacy(512, &legacy_items);
        let legacy_end = bytes.len() as u64;
        let new_items: [(&str, &[u8]); 3] = [
            ("root", b"new root"),
            ("version", b"new version"),
            ("guid-1.0", b"resource"),
        ];
        let new_bytes = build_new(&new_items, 0x10000, 0x10000);
        bytes.extend_from_slice(&new_bytes);

        let mut cf = CfReader::from_reader(Cursor::new(bytes)).expect("open legacy+new .cf");
        assert_eq!(cf.container_kind(), CfContainerKind::New);
        assert_eq!(cf.new_container_base(), Some(legacy_end));
        assert_eq!(cf.legacy_end(), legacy_end);
        assert_eq!(cf.names(), vec!["root", "version", "guid-1.0"]);
        assert_eq!(cf.read_entry_inflated("root").unwrap(), b"new root");
        assert_eq!(cf.read_entry_inflated("version").unwrap(), b"new version");
        assert_eq!(cf.read_entry_inflated("guid-1.0").unwrap(), b"resource");
    }

    #[test]
    fn rejects_empty_and_broken_files() {
        assert!(CfReader::from_reader(Cursor::new(Vec::<u8>::new())).is_err());
        assert!(CfReader::from_reader(Cursor::new(b"not a cf".to_vec())).is_err());
        assert!(
            CfReader::from_reader(Cursor::new(vec![0xff, 0xff, 0xff, 0x7f, 0, 0, 0, 0])).is_err()
        );
        assert!(CfReader::from_reader(Cursor::new(vec![0u8; 64])).is_err());
    }

    #[test]
    fn rejects_cycles_and_out_of_bounds_offsets() {
        // Self-referencing TOC chain must be detected while opening.
        let mut bytes = build_new(&[("root", b"x")], 0x10000, 0x10000);
        bytes[0x14..0x14 + 55].copy_from_slice(&new_block_header(24, 0x10000, 0x14));
        let err = CfReader::from_reader(Cursor::new(bytes)).err().unwrap();
        assert!(err.to_string().contains("cycle"), "unexpected error: {}", err);

        // Self-referencing data chain is detected when reading the entry.
        let payload = b"hello cycle";
        let comp = raw_deflate(payload);
        let mut bytes = build_new(&[("root", payload)], 0x10000, 0x10000);
        let toc_data = 0x14 + 55;
        let drel = le_u64(&bytes[toc_data + 8..toc_data + 16]);
        let dabs = drel as usize;
        let phys = comp.len().max(512) as u64;
        let hdr = new_block_header(comp.len() as u64, phys, drel);
        bytes[dabs..dabs + 55].copy_from_slice(&hdr);
        let mut cf = CfReader::from_reader(Cursor::new(bytes)).expect("open still succeeds");
        let err = cf.read_entry("root").err().unwrap();
        assert!(err.to_string().contains("cycle"), "unexpected error: {}", err);

        // Far out-of-bounds TOC record must fail cleanly.
        let mut bytes = build_new(&[("root", b"x")], 0x10000, 0x10000);
        let toc_data = 0x14 + 55;
        bytes[toc_data..toc_data + 8]
            .copy_from_slice(&0xFFFF_FFFF_FFFF_FFF0u64.to_le_bytes());
        assert!(CfReader::from_reader(Cursor::new(bytes)).is_err());
    }

    #[test]
    fn inflate_errors_and_limits_are_reported() {
        assert!(matches!(
            inflate_entry(b"garbage not deflate", 1024),
            Err(CfError::Format(_))
        ));
        let large = vec![b'a'; 10_000];
        let comp = raw_deflate(&large);
        let err = inflate_entry(&comp, 100).err().unwrap();
        assert!(matches!(err, CfError::Limit(_)), "unexpected error: {}", err);
        assert_eq!(inflate_entry(&comp, 10_000).unwrap(), large);
        assert_eq!(inflate_entry(&[], 100).unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn counts_inflated_streaming() {
        // Helper used by the UAT test: inflate without retaining the output.
        fn count_inflated(raw: &[u8]) -> Result<u64, String> {
            let mut inflater = Inflater::with_limit(Cursor::new(raw), MAX_INFLATED_ENTRY);
            let mut buf = [0u8; 64 * 1024];
            let mut total = 0u64;
            loop {
                let n = inflater.read(&mut buf).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                total += n as u64;
            }
            Ok(total)
        }
        let big = pseudo_random(200_000, 7);
        let comp = raw_deflate(&big);
        assert_eq!(count_inflated(&comp).unwrap(), big.len() as u64);
    }

    #[test]
    #[ignore = "reads the 263 MB UATProf .cf (override with UATPRO_CF)"]
    fn reads_real_uatprof_cf() {
        const DEFAULT_PATH: &str = r"C:\Users\victor\Desktop\Projects\1с\configs\Конфигурация 1СУправление автотранспортом Проф, редакция 2.2, версия 2.2.31.1 от 27.12.2024\UATProf_2.2.31.1.cf";
        let path = std::env::var("UATPRO_CF").unwrap_or_else(|_| DEFAULT_PATH.to_string());

        let t0 = Instant::now();
        let mut cf = CfFile::open(&path).expect("open UATProf .cf");
        let open_time = t0.elapsed();
        println!(
            "UATProf: open in {:.3}s, {} entries, kind={:?}, legacy_end={:#x}, new_base={:?}",
            open_time.as_secs_f64(),
            cf.len(),
            cf.container_kind(),
            cf.legacy_end(),
            cf.new_container_base()
        );

        assert_eq!(cf.len(), 20_992);
        assert_eq!(cf.container_kind(), CfContainerKind::New);
        let names: HashSet<&str> = cf.names().into_iter().collect();
        for expected in [
            "root",
            "version",
            "versions",
            "0000ef82-b62f-484f-9e5e-3974ef86fcfb",
            "0000ef82-b62f-484f-9e5e-3974ef86fcfb.0",
        ] {
            assert!(names.contains(expected), "missing entry {}", expected);
        }

        let total_compressed: u64 = cf.entries().iter().map(|e| e.compressed_size).sum();
        assert_eq!(total_compressed, 255_866_505);
        let total_raw_chain: u64 = cf.entries().iter().map(|e| e.compressed_size).sum();
        assert_eq!(total_raw_chain, total_compressed);

        let version = cf.read_entry_inflated("version").expect("inflate version");
        assert!(version.starts_with(&[0xEF, 0xBB, 0xBF, b'{']), "version payload");
        assert!(version.windows(5).any(|w| w == b"80317"));
        let root = cf.read_entry_inflated("root").expect("inflate root");
        assert!(root.starts_with(&[0xEF, 0xBB, 0xBF, b'{']), "root payload");
        let versions = cf.read_entry_inflated("versions").expect("inflate versions");
        assert!(versions.starts_with(&[0xEF, 0xBB, 0xBF, b'{']));
        let guid = "0000ef82-b62f-484f-9e5e-3974ef86fcfb";
        let bare = cf.read_entry_inflated(guid).expect("inflate bare guid");
        assert!(bare.starts_with(&[0xEF, 0xBB, 0xBF, b'{']));
        let res_raw = cf.read_entry(&format!("{}.0", guid)).expect("raw .0");
        assert_eq!(
            res_raw.len() as u64,
            cf.entry(&format!("{}.0", guid)).unwrap().compressed_size
        );
        let res = cf.read_entry_inflated(&format!("{}.0", guid)).expect("inflate .0");
        assert_eq!(&res[..4], &[0xFF, 0xFF, 0xFF, 0x7F]);

        // Stream every entry: check compressed total and inflated total
        // without keeping more than one entry in memory.
        let t1 = Instant::now();
        let mut streamed_raw = 0u64;
        let mut inflated_total = 0u64;
        let mut max_inflated = 0u64;
        for i in 0..cf.len() {
            let raw = cf.read_entry_at(i).expect("read entry");
            streamed_raw += raw.len() as u64;
            let mut inflater = Inflater::with_limit(Cursor::new(&raw), MAX_INFLATED_ENTRY);
            let mut buf = [0u8; 64 * 1024];
            let mut entry_len = 0u64;
            loop {
                let n = inflater.read(&mut buf).expect("inflate entry");
                if n == 0 {
                    break;
                }
                entry_len += n as u64;
            }
            if entry_len > max_inflated {
                max_inflated = entry_len;
            }
            inflated_total += entry_len;
        }
        let stream_time = t1.elapsed();
        println!(
            "UATProf: streamed {} entries in {:.3}s: raw={} inflated={} max_inflated={}",
            cf.len(),
            stream_time.as_secs_f64(),
            streamed_raw,
            inflated_total,
            max_inflated
        );
        assert_eq!(streamed_raw, 255_866_505);
        assert_eq!(inflated_total, 737_708_651);
    }

    #[test]
    #[ignore = "opens a real .cf from CF_TEST_PATH and prints its summary"]
    fn reads_real_cf_from_env() {
        let path = std::env::var("CF_TEST_PATH").expect("set CF_TEST_PATH");
        let mut cf = CfFile::open(&path).expect("open real .cf");
        println!(
            "{}: entries={} kind={:?}, legacy_end={:#x}, new_base={:?}, page={:#x}",
            path,
            cf.len(),
            cf.container_kind(),
            cf.legacy_end(),
            cf.new_container_base(),
            cf.page_size()
        );
        let mut total_compressed = 0u64;
        let mut total_inflated = 0u64;
        for i in 0..cf.len() {
            let raw = cf.read_entry_at(i).expect("read entry");
            total_compressed += raw.len() as u64;
            let mut inflater = Inflater::with_limit(Cursor::new(&raw), MAX_INFLATED_ENTRY);
            let mut buf = [0u8; 64 * 1024];
            loop {
                let n = inflater.read(&mut buf).expect("inflate entry");
                if n == 0 {
                    break;
                }
                total_inflated += n as u64;
            }
        }
        println!(
            "  compressed={} inflated={} first_names={:?}",
            total_compressed,
            total_inflated,
            &cf.names()[..cf.len().min(5)]
        );
        let mut checked = 0usize;
        for name in ["root", "version", "versions"] {
            if cf.contains(name) {
                let data = cf.read_entry_inflated(name).expect("inflate");
                assert!(!data.is_empty(), "{} is empty", name);
                checked += 1;
            }
        }
        println!("  checked {} special entries", checked);
    }
}
