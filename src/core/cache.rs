//! Fail-safe disk cache framework (W27-8).
//!
//! A small, reusable on-disk cache for derived artifacts: parsed form layouts,
//! metadata fragments, raw-table decode results, etc. Entries are keyed by
//! `(namespace, key)` and carry a [`SourceFingerprint`] (source path + size +
//! mtime + optional content hash) so a stale entry is invalidated automatically
//! when its source file changes.
//!
//! ## Layout
//!
//! ```text
//! <root>/
//!   forms/
//!     <fnv1a-64(key)>.r1c     # one self-describing binary file per entry
//!   layouts/
//!     ...
//!   raw/
//!     ...
//! ```
//!
//! `root` is normally [`StorageSettings::cache_dir_for`] (the per-base
//! directory `<cache_dir>/<base_hash>`) via [`Cache::for_base`], or any
//! explicit directory via [`Cache::new`] / [`Cache::with_settings`].
//!
//! Entry file format (all integers little-endian):
//!
//! | Offset | Size | Field |
//! |---|---|---|
//! | 0 | 8 | magic `R1CCACHE` |
//! | 8 | 2 | format version (`1`) |
//! | 10 | 2 | flags (bit 0: payload is raw DEFLATE) |
//! | 12 | 2 | namespace length |
//! | 14 | 4 | encoded source fingerprint length |
//! | 18 | 4 | key length |
//! | 22 | 8 | stored payload length |
//! | 30 | 8 | uncompressed payload length |
//! | 38 | 8 | FNV-1a 64 checksum of the stored payload |
//! | 46 | .. | namespace UTF-8, key UTF-8, source fingerprint, payload |
//!
//! Keys are **never** used as path components: the file name is the 16-hex
//! FNV-1a 64 digest of the key, and namespaces are restricted to
//! `[A-Za-z0-9_-]` (max 64 bytes), so a hostile key cannot escape the cache
//! root. The header also stores the original namespace/key, so a digest
//! collision is treated as a miss rather than returning foreign data.
//!
//! ## Safety
//!
//! * **Atomic writes**: payload is written to a unique temp file
//!   (`.tmp-<pid>-<counter>-<nanos>`) in the target namespace directory, flushed
//!   and renamed over the destination. Failed writes remove their temp file.
//! * **Fail-safe reads**: missing, truncated, corrupt, wrong-magic/version/flag,
//!   checksum-mismatched or undecodable entries return `None`; reads never panic
//!   on bad data.
//! * **Invalidation**: [`Cache::get`] compares the stored source fingerprint
//!   with the caller's; on mismatch the stale entry is removed and `None` is
//!   returned.
//! * **Limits**: [`Cache::prune`] evicts expired (by age), then oldest entries
//!   (by mtime, LRU-ish) until `max_entries` / `max_bytes` are satisfied.
//!   `put` accounts for entries already on disk on its first call, then
//!   triggers `prune` automatically when its in-memory size/count estimate
//!   crosses a configured limit. Caches built via [`Cache::with_settings`] /
//!   [`Cache::for_base`] use the runtime disk budget
//!   (`StorageSettings::resolved_cache_max_bytes`) and tighten the byte
//!   target under memory pressure: soft limit -> 3/4 of budget, hard limit ->
//!   1/2 of budget. `0` means unlimited for `max_entries` / `max_bytes`;
//!   `max_age = None` means no age limit.
//! * **Concurrency**: methods take `&self`; mutations are serialised per
//!   cache instance by a mutex, temp file names are unique per call, and reads
//!   do not take the lock (they see either the old or the new complete file).
//!
//! ## Compression
//!
//! When `StorageSettings::cache_compression` is true (default), payloads up to
//! the raw-DEFLATE inflate limit (64 MiB) are compressed with
//! [`crate::storage::deflate::encode`] and stored only if that is smaller than
//! the raw payload. The flag is recorded in the header, so a reader decodes
//! both compressed and uncompressed entries regardless of its own setting.
//! Compressed payloads above the 64 MiB inflate limit are stored raw.
//!
//! ## Example
//!
//! ```ignore
//! let cache = Cache::for_base(Path::new(r"D:\Bases\AccBase"));
//! let source = SourceFingerprint::from_path(&form_file).unwrap();
//! if let Some(bytes) = cache.get("forms", &form_key, &source) {
//!     // use cached serialized form/layout
//! } else {
//!     let bytes = parse_form(&form_file);
//!     cache.put("forms", &form_key, &source, &bytes).unwrap();
//! }
//! ```

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::mem::MIB;
use super::storage::{self, StorageSettings};
use crate::storage::deflate;

/// Entry file magic (`R1CCACHE`).
pub const CACHE_MAGIC: [u8; 8] = *b"R1CCACHE";
/// Current entry format version.
pub const CACHE_VERSION: u16 = 1;
/// Entry file extension (without the dot).
pub const CACHE_ENTRY_EXT: &str = "r1c";
/// Prefix of in-progress temporary files.
pub const CACHE_TEMP_PREFIX: &str = ".tmp-";
/// Maximum namespace length in bytes.
pub const MAX_NAMESPACE_LEN: usize = 64;
/// Maximum key length in bytes.
pub const MAX_KEY_LEN: usize = 64 * 1024;
/// Raw payloads at or above this size are stored uncompressed because
/// [`deflate::inflate_raw`] refuses to produce more than 64 MiB.
pub const DEFLATE_MAX_RAW: usize = 64 * 1024 * 1024;

const HEADER_LEN: usize = 46;
const FLAG_COMPRESSED: u16 = 0x0001;
const STALE_TEMP_AGE: Duration = Duration::from_secs(60 * 60);
const RENAME_ATTEMPTS: usize = 10;
const RENAME_RETRY_DELAY: Duration = Duration::from_millis(2);

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// FNV-1a 64-bit hash.
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// 16-hex-character FNV-1a 64 digest used as the entry file name.
pub fn key_digest(key: &str) -> String {
    format!("{:016x}", fnv1a_64(key.as_bytes()))
}

/// True when `namespace` is a safe directory name (`[A-Za-z0-9_-]`, 1..=64
/// bytes). There is deliberately no `.`, `/` or `\` in the alphabet.
pub fn is_valid_namespace(namespace: &str) -> bool {
    !namespace.is_empty()
        && namespace.len() <= MAX_NAMESPACE_LEN
        && namespace
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Keys are arbitrary non-empty UTF-8 strings up to [`MAX_KEY_LEN`] bytes;
/// they are hashed for the file name and never touch the path.
pub fn is_valid_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= MAX_KEY_LEN
}

/// Source identity for cache invalidation: source path, size, mtime (nanos
/// since the Unix epoch, `0` if unknown) and an optional content hash (`0` if
/// not computed).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct SourceFingerprint {
    pub path: String,
    pub size: u64,
    pub mtime_nanos: u64,
    pub content_hash: u64,
}

fn normalized_path(path: &Path) -> String {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    resolved.to_string_lossy().into_owned()
}

fn metadata_mtime_nanos(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

impl SourceFingerprint {
    /// Fingerprint from filesystem metadata (path + size + mtime). Returns
    /// `None` when `path` cannot be stat'ed.
    pub fn from_path(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        Some(SourceFingerprint {
            path: normalized_path(path),
            size: meta.len(),
            mtime_nanos: metadata_mtime_nanos(&meta),
            content_hash: 0,
        })
    }

    /// Metadata fingerprint plus an FNV-1a 64 hash of the file contents.
    /// Reads the whole file; avoid on multi-hundred-MB sources.
    pub fn from_path_hashed(path: &Path) -> Option<Self> {
        let data = fs::read(path).ok()?;
        let meta = fs::metadata(path).ok()?;
        Some(SourceFingerprint {
            path: normalized_path(path),
            size: data.len() as u64,
            mtime_nanos: metadata_mtime_nanos(&meta),
            content_hash: fnv1a_64(&data),
        })
    }

    /// Fingerprint for in-memory source bytes (mtime `0`, content hash set).
    pub fn from_bytes(path: &Path, bytes: &[u8]) -> Self {
        SourceFingerprint {
            path: normalized_path(path),
            size: bytes.len() as u64,
            mtime_nanos: 0,
            content_hash: fnv1a_64(bytes),
        }
    }

    /// Fingerprint for in-memory bytes identified by a stable label (e.g. a
    /// CONFIG entry name inside a `.dt`/`.cf` store, which has no filesystem
    /// path). The label is not canonicalized and mtime is `0`.
    pub fn from_label_bytes(label: &str, bytes: &[u8]) -> Self {
        SourceFingerprint {
            path: label.to_string(),
            size: bytes.len() as u64,
            mtime_nanos: 0,
            content_hash: fnv1a_64(bytes),
        }
    }

    /// Attach/replace the content hash.
    pub fn with_content_hash(mut self, content_hash: u64) -> Self {
        self.content_hash = content_hash;
        self
    }

    /// Deterministic text encoding used in the entry header.
    pub fn encode(&self) -> Vec<u8> {
        format!(
            "{}|{}|{}|{}",
            self.size, self.mtime_nanos, self.content_hash, self.path
        )
        .into_bytes()
    }

    /// Decode [`Self::encode`].
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(bytes).ok()?;
        let mut parts = text.splitn(4, '|');
        let size = parts.next()?.parse().ok()?;
        let mtime_nanos = parts.next()?.parse().ok()?;
        let content_hash = parts.next()?.parse().ok()?;
        let path = parts.next()?.to_string();
        Some(SourceFingerprint {
            size,
            mtime_nanos,
            content_hash,
            path,
        })
    }
}

/// A decoded cache entry as stored on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheEntry {
    pub namespace: String,
    pub key: String,
    pub source: SourceFingerprint,
    pub payload: Vec<u8>,
    /// True when the on-disk payload was raw-DEFLATE compressed.
    pub compressed: bool,
}

impl CacheEntry {
    /// File-name digest for this entry's key.
    pub fn digest(&self) -> String {
        key_digest(&self.key)
    }
}

/// Policy for one [`Cache`] instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachePolicy {
    /// Compress new payloads when that makes them smaller.
    pub compression: bool,
    /// Total size limit in bytes (`0` = unlimited).
    pub max_bytes: u64,
    /// Entry count limit (`0` = unlimited).
    pub max_entries: u64,
    /// Maximum entry age (`None` = unlimited); checked by [`Cache::prune`].
    pub max_age: Option<Duration>,
}

impl Default for CachePolicy {
    fn default() -> Self {
        CachePolicy {
            compression: true,
            max_bytes: storage::DEFAULT_CACHE_MAX_MB.saturating_mul(MIB),
            max_entries: 0,
            max_age: None,
        }
    }
}

impl CachePolicy {
    /// Policy derived from [`StorageSettings`]: compression flag and the
    /// runtime disk-cache limit (`resolved_cache_max_bytes`, i.e. `cache_max_mb`
    /// clamped by any configured memory limit); entry/age limits stay unlimited.
    pub fn from_settings(settings: &StorageSettings) -> Self {
        CachePolicy {
            compression: settings.cache_compression,
            max_bytes: settings.resolved_cache_max_bytes(),
            max_entries: 0,
            max_age: None,
        }
    }
}

/// Pressure for explicit limits and RSS (0 = unset).
fn pressure_for_limits(soft: u64, hard: u64, rss: u64) -> storage::MemoryPressure {
    if hard > 0 && rss >= hard {
        storage::MemoryPressure::HardLimit
    } else if soft > 0 && rss >= soft {
        storage::MemoryPressure::SoftLimit
    } else {
        storage::MemoryPressure::Ok
    }
}

/// Stats for one namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NamespaceStats {
    pub entries: u64,
    pub bytes: u64,
}

/// Whole-cache stats (`entries` / `bytes` plus a per-namespace breakdown).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CacheStats {
    pub entries: u64,
    pub bytes: u64,
    pub namespaces: BTreeMap<String, NamespaceStats>,
}

/// Result of [`Cache::prune`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PruneReport {
    /// Total entries removed (expired + over-entry limit + over-byte limit).
    pub removed_entries: u64,
    /// Total bytes of removed entries.
    pub removed_bytes: u64,
    pub remaining_entries: u64,
    pub remaining_bytes: u64,
    /// Stale `.tmp-*` files older than one hour that were removed.
    pub removed_temp_files: u64,
    pub removed_expired: u64,
    pub removed_over_entries: u64,
    pub removed_over_bytes: u64,
}

/// Disk cache rooted at one directory (normally a per-base cache dir).
#[derive(Debug)]
pub struct Cache {
    root: PathBuf,
    policy: CachePolicy,
    mutation_lock: Mutex<()>,
    approx_bytes: AtomicU64,
    approx_entries: AtomicU64,
    approx_initialized: AtomicBool,
    /// `(soft_limit_bytes, hard_limit_bytes)` copied from `StorageSettings`
    /// (0 = unset). `None` for explicit-policy caches that do not react to
    /// memory pressure.
    limits: Option<(u64, u64)>,
}

#[derive(Debug, Clone)]
struct ScannedEntry {
    path: PathBuf,
    namespace: String,
    len: u64,
    mtime: SystemTime,
}

impl Cache {
    /// Cache at `root` with [`CachePolicy::default`] (compression on, 512 MiB
    /// limit, no entry/age limit). Nothing is created until the first write.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self::with_policy(root, CachePolicy::default())
    }

    /// Cache at `root` with an explicit policy.
    pub fn with_policy(root: impl Into<PathBuf>, policy: CachePolicy) -> Self {
        Cache {
            root: root.into(),
            policy,
            mutation_lock: Mutex::new(()),
            approx_bytes: AtomicU64::new(0),
            approx_entries: AtomicU64::new(0),
            approx_initialized: AtomicBool::new(false),
            limits: None,
        }
    }

    /// Cache at an explicit directory using `settings.cache_compression` and
    /// `settings.resolved_cache_max_bytes()`; also reacts to the configured
    /// memory limits (soft limit -> prune to 3/4 of budget, hard -> 1/2).
    pub fn with_settings(root: impl Into<PathBuf>, settings: &StorageSettings) -> Self {
        let mut cache = Self::with_policy(root, CachePolicy::from_settings(settings));
        cache.limits = Some((
            settings.memory_limit_bytes(),
            settings.memory_hard_limit_bytes(),
        ));
        cache
    }

    /// Cache for `base_path` using explicit `settings`:
    /// root = `settings.cache_dir_for(base_path)`.
    pub fn for_base_with_settings(base_path: &Path, settings: &StorageSettings) -> Self {
        Self::with_settings(settings.cache_dir_for(base_path), settings)
    }

    /// Cache for `base_path` using the process-global [`storage_settings`]:
    /// root = `storage_settings().cache_dir_for(base_path)` (`<cache_dir>/<base_hash>`).
    ///
    /// [`storage_settings`]: super::storage::storage_settings
    pub fn for_base(base_path: &Path) -> Self {
        let settings = storage::storage_settings();
        Self::for_base_with_settings(base_path, &settings)
    }

    /// Cache root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Current policy.
    pub fn policy(&self) -> &CachePolicy {
        &self.policy
    }

    /// Builder: enable/disable compression for new puts.
    pub fn with_compression(mut self, compression: bool) -> Self {
        self.policy.compression = compression;
        self
    }

    /// Builder: total size limit in bytes (`0` = unlimited).
    pub fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.policy.max_bytes = max_bytes;
        self
    }

    /// Builder: entry count limit (`0` = unlimited).
    pub fn with_max_entries(mut self, max_entries: u64) -> Self {
        self.policy.max_entries = max_entries;
        self
    }

    /// Builder: maximum entry age (`None` = unlimited).
    pub fn with_max_age(mut self, max_age: Option<Duration>) -> Self {
        self.policy.max_age = max_age;
        self
    }

    /// Directory for `namespace`, or `None` if the namespace is invalid.
    pub fn namespace_dir(&self, namespace: &str) -> Option<PathBuf> {
        if is_valid_namespace(namespace) {
            Some(self.root.join(namespace))
        } else {
            None
        }
    }

    /// Path of the entry file for `(namespace, key)`, or `None` if invalid.
    pub fn entry_path(&self, namespace: &str, key: &str) -> Option<PathBuf> {
        if !is_valid_namespace(namespace) || !is_valid_key(key) {
            return None;
        }
        Some(
            self.root
                .join(namespace)
                .join(format!("{}.{}", key_digest(key), CACHE_ENTRY_EXT)),
        )
    }

    /// Store `payload` under `(namespace, key)` for `source`. Atomic
    /// (temp file + rename). Invalid namespace/key -> `InvalidInput`.
    pub fn put(
        &self,
        namespace: &str,
        key: &str,
        source: &SourceFingerprint,
        payload: &[u8],
    ) -> io::Result<()> {
        let dest = self.entry_path(namespace, key).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "invalid cache namespace/key (namespace={:?}, key_len={})",
                    namespace,
                    key.len()
                ),
            )
        })?;
        let bytes = encode_entry(namespace, key, source, payload, self.policy.compression);
        let file_len = bytes.len() as u64;
        let mut replaced = false;
        let mut old_len = 0u64;
        {
            let _guard = self.lock_mutations();
            // On the first write in this instance, account for entries that
            // already exist on disk so an over-budget warm cache prunes itself
            // instead of growing unchecked until restart.
            if !self.approx_initialized.swap(true, Ordering::SeqCst) {
                self.refresh_approx();
            }
            if let Ok(meta) = fs::metadata(&dest) {
                if meta.is_file() {
                    replaced = true;
                    old_len = meta.len();
                }
            }
            let dir = self.root.join(namespace);
            fs::create_dir_all(&dir)?;
            let tmp = write_temp_file(&dir, &bytes)?;
            if let Err(err) = replace_file(&tmp, &dest) {
                let _ = fs::remove_file(&tmp);
                return Err(err);
            }
        }
        self.approx_bytes.fetch_add(file_len, Ordering::Relaxed);
        if old_len > 0 {
            let mut current = self.approx_bytes.load(Ordering::Relaxed);
            loop {
                let next = current.saturating_sub(old_len);
                match self.approx_bytes.compare_exchange_weak(
                    current,
                    next,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => break,
                    Err(actual) => current = actual,
                }
            }
        }
        if !replaced {
            self.approx_entries.fetch_add(1, Ordering::Relaxed);
        }
        let target_bytes = self.effective_target_bytes();
        let target_entries = self.policy.max_entries;
        let over_bytes =
            target_bytes > 0 && self.approx_bytes.load(Ordering::Relaxed) > target_bytes;
        let over_entries =
            target_entries > 0 && self.approx_entries.load(Ordering::Relaxed) > target_entries;
        if over_bytes || over_entries {
            let _ = self.prune_inner(target_bytes, target_entries);
        }
        Ok(())
    }

    /// Byte target for auto-pruning: the policy budget, tightened under memory
    /// pressure (soft -> 3/4, hard -> 1/2). `0` means unlimited.
    fn effective_target_bytes(&self) -> u64 {
        let budget = self.policy.max_bytes;
        if budget == 0 {
            return 0;
        }
        let pressure = match self.limits {
            Some((soft, hard)) => {
                pressure_for_limits(soft, hard, super::mem::current_rss_bytes())
            }
            None => storage::MemoryPressure::Ok,
        };
        match pressure {
            storage::MemoryPressure::Ok => budget,
            storage::MemoryPressure::SoftLimit => budget.saturating_sub(budget / 4),
            storage::MemoryPressure::HardLimit => budget / 2,
        }
    }

    /// Current memory pressure implied by the limits captured at construction
    /// (always `Ok` for explicit-policy caches).
    pub fn memory_pressure(&self) -> storage::MemoryPressure {
        match self.limits {
            Some((soft, hard)) => {
                pressure_for_limits(soft, hard, super::mem::current_rss_bytes())
            }
            None => storage::MemoryPressure::Ok,
        }
    }

    /// Read the payload for `(namespace, key)` if present and its stored
    /// source fingerprint equals `source`. On a fingerprint mismatch the stale
    /// entry is removed and `None` is returned. Any I/O or format problem is a
    /// miss (`None`), never a panic.
    pub fn get(
        &self,
        namespace: &str,
        key: &str,
        source: &SourceFingerprint,
    ) -> Option<Vec<u8>> {
        let path = self.entry_path(namespace, key)?;
        let entry = self.read_entry_at(&path, namespace, key)?;
        if &entry.source != source {
            let _ = fs::remove_file(&path);
            return None;
        }
        Some(entry.payload)
    }

    /// Decode the full entry (payload + stored metadata) without checking the
    /// expected source fingerprint.
    pub fn read_entry(&self, namespace: &str, key: &str) -> Option<CacheEntry> {
        let path = self.entry_path(namespace, key)?;
        self.read_entry_at(&path, namespace, key)
    }

    fn read_entry_at(&self, path: &Path, namespace: &str, key: &str) -> Option<CacheEntry> {
        let data = fs::read(path).ok()?;
        decode_entry(&data, namespace, key)
    }

    /// True when the entry file exists (does not validate its contents).
    pub fn contains(&self, namespace: &str, key: &str) -> bool {
        self.entry_path(namespace, key)
            .map(|p| p.is_file())
            .unwrap_or(false)
    }

    /// Remove one entry. Returns `true` when a file was removed.
    pub fn remove(&self, namespace: &str, key: &str) -> bool {
        let Some(path) = self.entry_path(namespace, key) else {
            return false;
        };
        let _guard = self.lock_mutations();
        let size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if fs::remove_file(&path).is_err() {
            return false;
        }
        let _ = self
            .approx_bytes
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                Some(v.saturating_sub(size))
            });
        let _ = self
            .approx_entries
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                Some(v.saturating_sub(1))
            });
        true
    }

    /// Remove every entry in `namespace` (and its directory). Returns the
    /// number of entry files removed. Invalid namespace -> `InvalidInput`.
    pub fn clear_namespace(&self, namespace: &str) -> io::Result<u64> {
        let dir = self.namespace_dir(namespace).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid cache namespace '{}'", namespace),
            )
        })?;
        let _guard = self.lock_mutations();
        let removed = count_entry_files(&dir);
        match fs::remove_dir_all(&dir) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(err) => return Err(err),
        }
        self.refresh_approx();
        Ok(removed)
    }

    /// Remove all cache namespaces under the root. Unknown files/directories
    /// in the root are left untouched.
    pub fn clear_all(&self) -> io::Result<()> {
        let _guard = self.lock_mutations();
        let entries = match fs::read_dir(&self.root) {
            Ok(rd) => rd,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                self.reset_approx();
                return Ok(());
            }
            Err(err) => return Err(err),
        };
        let mut first_err = None;
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            if !is_valid_namespace(name) {
                continue;
            }
            if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            if let Err(err) = fs::remove_dir_all(entry.path()) {
                if err.kind() != io::ErrorKind::NotFound && first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }
        self.reset_approx();
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// Evict expired entries (by `max_age`), then oldest entries (by mtime)
    /// until `max_entries` and `max_bytes` are satisfied. Also removes stale
    /// temp files older than one hour. Updates the internal limit estimate.
    pub fn prune(&self) -> io::Result<PruneReport> {
        self.prune_inner(self.policy.max_bytes, self.policy.max_entries)
    }

    fn prune_inner(&self, max_bytes: u64, max_entries: u64) -> io::Result<PruneReport> {
        let _guard = self.lock_mutations();
        let mut report = PruneReport::default();
        report.removed_temp_files = self.cleanup_stale_temps();
        let mut files = self.scan_entries();
        let now = SystemTime::now();

        if let Some(max_age) = self.policy.max_age {
            let mut kept = Vec::with_capacity(files.len());
            for file in files {
                let expired = now
                    .duration_since(file.mtime)
                    .map(|age| age > max_age)
                    .unwrap_or(false);
                if expired {
                    if remove_scanned(&file, &mut report) {
                        report.removed_expired += 1;
                    }
                } else {
                    kept.push(file);
                }
            }
            files = kept;
        }

        files.sort_by(|a, b| a.mtime.cmp(&b.mtime).then_with(|| a.path.cmp(&b.path)));

        if max_entries > 0 && files.len() as u64 > max_entries {
            let excess = files.len() as u64 - max_entries;
            let mut removed = 0u64;
            let mut kept = Vec::with_capacity(files.len());
            for file in files {
                if removed < excess && remove_scanned(&file, &mut report) {
                    report.removed_over_entries += 1;
                    removed += 1;
                } else {
                    kept.push(file);
                }
            }
            files = kept;
        }

        if max_bytes > 0 {
            let mut total: u64 = files.iter().map(|f| f.len).sum();
            if total > max_bytes {
                let mut kept = Vec::with_capacity(files.len());
                for file in files {
                    if total > max_bytes && remove_scanned(&file, &mut report) {
                        total = total.saturating_sub(file.len);
                        report.removed_over_bytes += 1;
                    } else {
                        kept.push(file);
                    }
                }
                files = kept;
            }
        }

        report.remaining_entries = files.len() as u64;
        report.remaining_bytes = files.iter().map(|f| f.len).sum();
        self.approx_entries
            .store(report.remaining_entries, Ordering::Relaxed);
        self.approx_bytes
            .store(report.remaining_bytes, Ordering::Relaxed);
        Ok(report)
    }

    /// Scan the cache root and compute entry counts and sizes. Unreadable
    /// files/directories are skipped.
    pub fn stats(&self) -> CacheStats {
        let mut stats = CacheStats::default();
        for file in self.scan_entries() {
            let ns = stats.namespaces.entry(file.namespace).or_default();
            ns.entries += 1;
            ns.bytes += file.len;
            stats.entries += 1;
            stats.bytes += file.len;
        }
        stats
    }

    /// Stats for one namespace (zeros for missing or invalid namespaces).
    pub fn namespace_stats(&self, namespace: &str) -> NamespaceStats {
        if !is_valid_namespace(namespace) {
            return NamespaceStats::default();
        }
        let mut stats = NamespaceStats::default();
        for file in scan_namespace_dir(&self.root.join(namespace), namespace) {
            stats.entries += 1;
            stats.bytes += file.len;
        }
        stats
    }

    fn lock_mutations(&self) -> std::sync::MutexGuard<'_, ()> {
        self.mutation_lock
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    fn reset_approx(&self) {
        self.approx_bytes.store(0, Ordering::Relaxed);
        self.approx_entries.store(0, Ordering::Relaxed);
    }

    fn refresh_approx(&self) {
        let stats = self.stats();
        self.approx_bytes.store(stats.bytes, Ordering::Relaxed);
        self.approx_entries.store(stats.entries, Ordering::Relaxed);
    }

    fn scan_entries(&self) -> Vec<ScannedEntry> {
        let mut out = Vec::new();
        let Ok(entries) = fs::read_dir(&self.root) else {
            return out;
        };
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            if !is_valid_namespace(name) {
                continue;
            }
            if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            out.extend(scan_namespace_dir(&entry.path(), name));
        }
        out
    }

    fn cleanup_stale_temps(&self) -> u64 {
        let mut removed = 0u64;
        let Ok(entries) = fs::read_dir(&self.root) else {
            return 0;
        };
        let now = SystemTime::now();
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            if !is_valid_namespace(name) {
                continue;
            }
            if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let Ok(files) = fs::read_dir(entry.path()) else {
                continue;
            };
            for file in files.flatten() {
                let temp_name = file.file_name();
                let Some(temp_name) = temp_name.to_str() else {
                    continue;
                };
                if !temp_name.starts_with(CACHE_TEMP_PREFIX) {
                    continue;
                }
                let Ok(meta) = file.metadata() else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }
                let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
                let stale = now
                    .duration_since(mtime)
                    .map(|age| age > STALE_TEMP_AGE)
                    .unwrap_or(false);
                if stale && fs::remove_file(file.path()).is_ok() {
                    removed += 1;
                }
            }
        }
        removed
    }
}

fn count_entry_files(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|e| {
            let name = e.file_name();
            let Some(name) = name.to_str() else {
                return false;
            };
            is_entry_filename(name) && e.file_type().map(|t| t.is_file()).unwrap_or(false)
        })
        .count() as u64
}

fn scan_namespace_dir(dir: &Path, namespace: &str) -> Vec<ScannedEntry> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if !is_entry_filename(name) {
            continue;
        }
        if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        out.push(ScannedEntry {
            path: entry.path(),
            namespace: namespace.to_string(),
            len: meta.len(),
            mtime: meta.modified().unwrap_or(UNIX_EPOCH),
        });
    }
    out
}

fn is_entry_filename(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".r1c") else {
        return false;
    };
    stem.len() == 16 && stem.bytes().all(|b| b.is_ascii_hexdigit())
}

fn remove_scanned(file: &ScannedEntry, report: &mut PruneReport) -> bool {
    match fs::remove_file(&file.path) {
        Ok(()) => {
            report.removed_entries += 1;
            report.removed_bytes += file.len;
            true
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            report.removed_entries += 1;
            report.removed_bytes += file.len;
            true
        }
        Err(_) => false,
    }
}

fn unique_temp_path(dir: &Path) -> PathBuf {
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    dir.join(format!(
        "{}{}-{}-{}",
        CACHE_TEMP_PREFIX,
        std::process::id(),
        counter,
        nanos
    ))
}

fn write_temp_file(dir: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    for _ in 0..32 {
        let tmp = unique_temp_path(dir);
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(mut file) => {
                let result = file.write_all(bytes).and_then(|_| file.flush());
                drop(file);
                if let Err(err) = result {
                    let _ = fs::remove_file(&tmp);
                    return Err(err);
                }
                return Ok(tmp);
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a unique cache temp file name",
    ))
}

fn replace_file(tmp: &Path, dest: &Path) -> io::Result<()> {
    let mut last_err = None;
    for attempt in 0..RENAME_ATTEMPTS {
        match fs::rename(tmp, dest) {
            Ok(()) => return Ok(()),
            Err(err)
                if attempt + 1 < RENAME_ATTEMPTS
                    && matches!(
                        err.kind(),
                        io::ErrorKind::PermissionDenied | io::ErrorKind::AlreadyExists
                    ) =>
            {
                last_err = Some(err);
                std::thread::sleep(RENAME_RETRY_DELAY);
            }
            Err(err) => return Err(err),
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::other("cache rename failed")))
}

fn encode_entry(
    namespace: &str,
    key: &str,
    source: &SourceFingerprint,
    payload: &[u8],
    compression: bool,
) -> Vec<u8> {
    let compressed = if compression && !payload.is_empty() && payload.len() < DEFLATE_MAX_RAW {
        let encoded = deflate::encode(payload);
        if encoded.len() < payload.len() {
            Some(encoded)
        } else {
            None
        }
    } else {
        None
    };
    let (flags, stored): (u16, &[u8]) = match compressed.as_deref() {
        Some(encoded) => (FLAG_COMPRESSED, encoded),
        None => (0, payload),
    };
    let namespace_bytes = namespace.as_bytes();
    let key_bytes = key.as_bytes();
    let source_bytes = source.encode();
    let mut out = Vec::with_capacity(
        HEADER_LEN
            + namespace_bytes.len()
            + key_bytes.len()
            + source_bytes.len()
            + stored.len(),
    );
    out.extend_from_slice(&CACHE_MAGIC);
    out.extend_from_slice(&CACHE_VERSION.to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&(namespace_bytes.len() as u16).to_le_bytes());
    out.extend_from_slice(&(source_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&(key_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&(stored.len() as u64).to_le_bytes());
    out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    out.extend_from_slice(&fnv1a_64(stored).to_le_bytes());
    out.extend_from_slice(namespace_bytes);
    out.extend_from_slice(key_bytes);
    out.extend_from_slice(&source_bytes);
    out.extend_from_slice(stored);
    out
}

fn decode_entry(data: &[u8], expected_namespace: &str, expected_key: &str) -> Option<CacheEntry> {
    if data.len() < HEADER_LEN {
        return None;
    }
    if data[..8] != CACHE_MAGIC {
        return None;
    }
    let version = read_u16(data, 8)?;
    if version != CACHE_VERSION {
        return None;
    }
    let flags = read_u16(data, 10)?;
    if flags & !FLAG_COMPRESSED != 0 {
        return None;
    }
    let namespace_len = read_u16(data, 12)? as usize;
    let source_len = read_u32(data, 14)? as usize;
    let key_len = read_u32(data, 18)? as usize;
    let stored_len = usize::try_from(read_u64(data, 22)?).ok()?;
    let raw_len = usize::try_from(read_u64(data, 30)?).ok()?;
    let checksum = read_u64(data, 38)?;

    let namespace_end = HEADER_LEN.checked_add(namespace_len)?;
    let key_end = namespace_end.checked_add(key_len)?;
    let source_end = key_end.checked_add(source_len)?;
    let payload_end = source_end.checked_add(stored_len)?;
    if payload_end != data.len() {
        return None;
    }

    let namespace = std::str::from_utf8(&data[HEADER_LEN..namespace_end]).ok()?;
    let key = std::str::from_utf8(&data[namespace_end..key_end]).ok()?;
    if namespace != expected_namespace || key != expected_key {
        return None;
    }
    let source = SourceFingerprint::decode(&data[key_end..source_end])?;
    let stored = &data[source_end..payload_end];
    if fnv1a_64(stored) != checksum {
        return None;
    }

    let compressed = flags & FLAG_COMPRESSED != 0;
    let payload = if compressed {
        if raw_len > DEFLATE_MAX_RAW {
            return None;
        }
        let inflated = deflate::inflate_raw(stored).ok()?;
        if inflated.len() != raw_len {
            return None;
        }
        inflated
    } else {
        if raw_len != stored.len() {
            return None;
        }
        stored.to_vec()
    };

    Some(CacheEntry {
        namespace: namespace.to_string(),
        key: key.to_string(),
        source,
        payload,
        compressed,
    })
}

fn read_u16(data: &[u8], offset: usize) -> Option<u16> {
    let bytes: [u8; 2] = data.get(offset..offset.checked_add(2)?)?.try_into().ok()?;
    Some(u16::from_le_bytes(bytes))
}

fn read_u32(data: &[u8], offset: usize) -> Option<u32> {
    let bytes: [u8; 4] = data.get(offset..offset.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn read_u64(data: &[u8], offset: usize) -> Option<u64> {
    let bytes: [u8; 8] = data.get(offset..offset.checked_add(8)?)?.try_into().ok()?;
    Some(u64::from_le_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let counter = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "remove1c-cache-test-{}-{}-{}-{}",
                tag,
                std::process::id(),
                counter,
                nanos
            ));
            fs::create_dir_all(&path).unwrap();
            TempDir { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn source(tag: &str) -> SourceFingerprint {
        SourceFingerprint {
            path: format!("src/{}", tag),
            size: 10,
            mtime_nanos: 1,
            content_hash: 0,
        }
    }

    fn set_mtime(path: &Path, time: SystemTime) {
        OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(time)
            .unwrap();
    }

    fn dir_names(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn put_get_roundtrip_miss_and_remove() {
        let dir = TempDir::new("roundtrip");
        let cache = Cache::new(dir.path()).with_compression(false);
        let src = source("base");
        assert_eq!(cache.get("forms", "k1", &src), None);
        assert!(!cache.contains("forms", "k1"));

        cache.put("forms", "k1", &src, b"hello world").unwrap();
        assert_eq!(cache.get("forms", "k1", &src), Some(b"hello world".to_vec()));
        assert!(cache.contains("forms", "k1"));
        let entry = cache.read_entry("forms", "k1").unwrap();
        assert_eq!(entry.namespace, "forms");
        assert_eq!(entry.key, "k1");
        assert_eq!(entry.source, src);
        assert_eq!(entry.digest(), key_digest("k1"));
        assert!(!entry.compressed);

        let bin: Vec<u8> = (0..=255u8).cycle().take(10_000).collect();
        cache.put("layouts", "bin", &src, &bin).unwrap();
        assert_eq!(cache.get("layouts", "bin", &src), Some(bin));

        cache.put("raw", "empty", &src, b"").unwrap();
        assert_eq!(cache.get("raw", "empty", &src), Some(Vec::new()));

        assert_eq!(cache.get("forms", "missing", &src), None);
        assert_eq!(cache.get("layouts", "k1", &src), None);

        assert!(cache.remove("forms", "k1"));
        assert!(!cache.remove("forms", "k1"));
        assert_eq!(cache.get("forms", "k1", &src), None);

        let stats = cache.stats();
        assert_eq!(stats.entries, 2);
        assert_eq!(stats.namespaces.get("layouts").unwrap().entries, 1);
        assert_eq!(stats.namespaces.get("raw").unwrap().entries, 1);
        assert_eq!(cache.namespace_stats("layouts").entries, 1);
        assert_eq!(cache.namespace_stats("../bad").entries, 0);
    }

    #[test]
    fn corruption_truncation_and_version_mismatch_ignored() {
        let dir = TempDir::new("corrupt");
        let cache = Cache::new(dir.path()).with_compression(false);
        let src = source("s");
        let payload = b"payload-1234567890";
        cache.put("forms", "k", &src, payload).unwrap();
        let path = cache.entry_path("forms", "k").unwrap();
        let original = fs::read(&path).unwrap();

        let mut bad = original.clone();
        let last = bad.len() - 1;
        bad[last] ^= 0xFF;
        fs::write(&path, &bad).unwrap();
        assert_eq!(cache.get("forms", "k", &src), None);

        fs::write(&path, &original[..original.len() / 2]).unwrap();
        assert_eq!(cache.get("forms", "k", &src), None);

        fs::write(&path, b"").unwrap();
        assert_eq!(cache.get("forms", "k", &src), None);

        fs::write(&path, &original[..HEADER_LEN]).unwrap();
        assert_eq!(cache.get("forms", "k", &src), None);

        let mut bad = original.clone();
        bad[0] = b'X';
        fs::write(&path, &bad).unwrap();
        assert_eq!(cache.get("forms", "k", &src), None);

        let mut bad = original.clone();
        bad[8..10].copy_from_slice(&(CACHE_VERSION + 1).to_le_bytes());
        fs::write(&path, &bad).unwrap();
        assert_eq!(cache.get("forms", "k", &src), None);

        let mut bad = original.clone();
        bad[10..12].copy_from_slice(&0x8000u16.to_le_bytes());
        fs::write(&path, &bad).unwrap();
        assert_eq!(cache.get("forms", "k", &src), None);

        let mut bad = original.clone();
        bad.push(0);
        fs::write(&path, &bad).unwrap();
        assert_eq!(cache.get("forms", "k", &src), None);

        // Every single-byte corruption of the fixed header is rejected.
        for offset in 0..HEADER_LEN {
            let mut bad = original.clone();
            bad[offset] ^= 0xFF;
            fs::write(&path, &bad).unwrap();
            assert_eq!(cache.get("forms", "k", &src), None, "offset {}", offset);
        }

        fs::write(&path, &original).unwrap();
        assert_eq!(cache.get("forms", "k", &src), Some(payload.to_vec()));
        // Wrong key with valid file headers is a digest collision miss.
        let other = cache.entry_path("forms", "other").unwrap();
        fs::write(&other, &original).unwrap();
        assert_eq!(cache.get("forms", "other", &src), None);
    }

    #[test]
    fn source_fingerprint_change_invalidates() {
        let dir = TempDir::new("fingerprint");
        let src_path = dir.path().join("source.bin");
        fs::write(&src_path, b"aaaa").unwrap();
        let fp1 = SourceFingerprint::from_path(&src_path).unwrap();
        assert!(fp1.path.contains("source.bin"));
        let cache = Cache::new(dir.path().join("cache")).with_compression(false);
        cache.put("forms", "k", &fp1, b"v1").unwrap();
        assert_eq!(cache.get("forms", "k", &fp1), Some(b"v1".to_vec()));

        let fp1_again = SourceFingerprint::from_path(&src_path).unwrap();
        assert_eq!(fp1, fp1_again);
        assert_eq!(cache.get("forms", "k", &fp1_again), Some(b"v1".to_vec()));

        // Same size, different mtime -> different fingerprint, stale entry gone.
        let explicit = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        set_mtime(&src_path, explicit);
        let fp2 = SourceFingerprint::from_path(&src_path).unwrap();
        assert_eq!(fp1.size, fp2.size);
        assert_ne!(fp1.mtime_nanos, fp2.mtime_nanos);
        assert_ne!(fp1, fp2);
        assert_eq!(cache.get("forms", "k", &fp2), None);
        assert!(!cache.contains("forms", "k"));

        // Content hash catches edits when size and mtime are unchanged.
        fs::write(&src_path, b"bbbb").unwrap();
        set_mtime(&src_path, explicit);
        let h1 = SourceFingerprint::from_path_hashed(&src_path).unwrap();
        assert_ne!(h1.content_hash, 0);
        cache.put("forms", "k", &h1, b"v2").unwrap();
        assert_eq!(cache.get("forms", "k", &h1), Some(b"v2".to_vec()));
        fs::write(&src_path, b"cccc").unwrap();
        set_mtime(&src_path, explicit);
        let h2 = SourceFingerprint::from_path_hashed(&src_path).unwrap();
        assert_eq!(h1.size, h2.size);
        assert_eq!(h1.mtime_nanos, h2.mtime_nanos);
        assert_ne!(h1.content_hash, h2.content_hash);
        assert_eq!(cache.get("forms", "k", &h2), None);

        let b1 = SourceFingerprint::from_bytes(Path::new("mem/x"), b"abc");
        let b2 = SourceFingerprint::from_bytes(Path::new("mem/x"), b"abd");
        assert_ne!(b1, b2);
        assert_eq!(b1.clone().with_content_hash(7).content_hash, 7);
        let label = SourceFingerprint::from_label_bytes("guid.0", b"abc");
        assert_eq!(label.path, "guid.0");
        assert_eq!(label.content_hash, b1.content_hash);
        assert_eq!(SourceFingerprint::decode(&label.encode()), Some(label));
        assert_eq!(SourceFingerprint::decode(&b1.encode()), Some(b1));
        assert!(SourceFingerprint::from_path(&dir.path().join("missing")).is_none());
        assert!(SourceFingerprint::from_path_hashed(&dir.path().join("missing")).is_none());
    }

    #[test]
    fn atomic_write_leaves_no_temp_files() {
        let dir = TempDir::new("atomic");
        let cache = Cache::new(dir.path()).with_compression(false);
        let src = source("s");
        for i in 0..20u8 {
            cache
                .put("forms", &format!("key-{}", i), &src, &vec![i; 1024])
                .unwrap();
        }
        let ns_dir = cache.namespace_dir("forms").unwrap();
        let names = dir_names(&ns_dir);
        assert_eq!(names.len(), 20);
        assert!(names
            .iter()
            .all(|n| n.ends_with(".r1c") && !n.starts_with(CACHE_TEMP_PREFIX)));

        // A failing rename (destination is a directory) cleans up its temp file.
        let dest = cache.entry_path("forms", "blocked").unwrap();
        fs::create_dir_all(&dest).unwrap();
        assert!(cache.put("forms", "blocked", &src, b"data").is_err());
        let temps: Vec<String> = dir_names(&ns_dir)
            .into_iter()
            .filter(|n| n.starts_with(CACHE_TEMP_PREFIX))
            .collect();
        assert!(temps.is_empty(), "temp files left: {:?}", temps);

        // Overwrite replaces the existing entry atomically.
        cache.put("forms", "key-0", &src, b"new").unwrap();
        assert_eq!(cache.get("forms", "key-0", &src), Some(b"new".to_vec()));
        assert_eq!(cache.stats().entries, 20);
    }

    #[test]
    fn prune_by_entries_bytes_and_age() {
        let dir = TempDir::new("prune");
        let src = source("s");

        // --- max_entries: keep the two newest by mtime
        let entries_root = dir.path().join("entries");
        let unlimited = Cache::new(&entries_root).with_compression(false);
        for (i, key) in ["a", "b", "c", "d"].iter().enumerate() {
            unlimited
                .put("forms", key, &src, &vec![b'x'; 128])
                .unwrap();
            let path = unlimited.entry_path("forms", key).unwrap();
            set_mtime(
                &path,
                UNIX_EPOCH + Duration::from_secs(1_000 + 1_000 * i as u64),
            );
        }
        assert_eq!(unlimited.stats().entries, 4);
        let limited = Cache::new(&entries_root)
            .with_compression(false)
            .with_max_entries(2);
        let report = limited.prune().unwrap();
        assert_eq!(report.removed_entries, 2);
        assert_eq!(report.removed_over_entries, 2);
        assert_eq!(report.remaining_entries, 2);
        assert!(limited.contains("forms", "c"));
        assert!(limited.contains("forms", "d"));
        assert!(!limited.contains("forms", "a"));
        assert!(!limited.contains("forms", "b"));

        // --- max_bytes: keep the newest entries within the byte budget
        let bytes_root = dir.path().join("bytes");
        let unlimited = Cache::new(&bytes_root).with_compression(false);
        for (i, key) in ["a", "b", "c", "d"].iter().enumerate() {
            unlimited
                .put("forms", key, &src, &vec![b'y'; 1000])
                .unwrap();
            let path = unlimited.entry_path("forms", key).unwrap();
            set_mtime(
                &path,
                UNIX_EPOCH + Duration::from_secs(2_000 + 1_000 * i as u64),
            );
        }
        let file_len = fs::metadata(unlimited.entry_path("forms", "d").unwrap())
            .unwrap()
            .len();
        let byte_limited = Cache::new(&bytes_root)
            .with_compression(false)
            .with_max_bytes(file_len * 2);
        let report = byte_limited.prune().unwrap();
        assert_eq!(report.removed_entries, 2);
        assert_eq!(report.removed_over_bytes, 2);
        assert_eq!(report.remaining_entries, 2);
        assert_eq!(report.remaining_bytes, file_len * 2);
        assert!(byte_limited.contains("forms", "c"));
        assert!(byte_limited.contains("forms", "d"));
        let stats = byte_limited.stats();
        assert_eq!(stats.entries, 2);
        assert_eq!(stats.bytes, file_len * 2);

        // --- max_age: expire old entries, keep recent ones
        let age_root = dir.path().join("age");
        let unlimited = Cache::new(&age_root).with_compression(false);
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        unlimited.put("forms", "old", &src, b"old").unwrap();
        unlimited.put("forms", "new", &src, b"new").unwrap();
        set_mtime(
            &unlimited.entry_path("forms", "old").unwrap(),
            UNIX_EPOCH + Duration::from_secs(now_secs - 10_000),
        );
        let aged = Cache::new(&age_root)
            .with_compression(false)
            .with_max_age(Some(Duration::from_secs(100)));
        let report = aged.prune().unwrap();
        assert_eq!(report.removed_expired, 1);
        assert_eq!(report.removed_entries, 1);
        assert_eq!(report.remaining_entries, 1);
        assert!(!aged.contains("forms", "old"));
        assert!(aged.contains("forms", "new"));

        // --- put auto-prunes when approximate counters cross limits
        let auto_root = dir.path().join("auto");
        let auto = Cache::new(&auto_root)
            .with_compression(false)
            .with_max_entries(2);
        for i in 0..6 {
            auto.put("forms", &format!("k{}", i), &src, b"payload")
                .unwrap();
        }
        assert!(auto.stats().entries <= 2, "entries: {}", auto.stats().entries);
        let auto_bytes = Cache::new(dir.path().join("auto-bytes"))
            .with_compression(false)
            .with_max_bytes(2200);
        for i in 0..6 {
            auto_bytes
                .put("forms", &format!("k{}", i), &src, &vec![b'z'; 1000])
                .unwrap();
        }
        assert!(
            auto_bytes.stats().bytes <= 2200,
            "bytes: {}",
            auto_bytes.stats().bytes
        );
    }

    #[test]
    fn namespace_clear_and_clear_all() {
        let dir = TempDir::new("clear");
        let root = dir.path().join("cache");
        let cache = Cache::new(&root).with_compression(false);
        let src = source("s");
        cache.put("forms", "k1", &src, b"1").unwrap();
        cache.put("forms", "k2", &src, b"2").unwrap();
        cache.put("layouts", "k1", &src, b"3").unwrap();
        assert_eq!(cache.stats().entries, 3);

        assert_eq!(cache.clear_namespace("forms").unwrap(), 2);
        assert_eq!(cache.namespace_stats("forms").entries, 0);
        assert!(!cache.contains("forms", "k1"));
        assert!(cache.contains("layouts", "k1"));
        assert_eq!(cache.clear_namespace("forms").unwrap(), 0);
        assert!(cache.clear_namespace("../bad").is_err());

        // Foreign files/directories (invalid namespace names) are never
        // touched by clear_all; valid namespace dirs are removed.
        fs::write(root.join("keep.txt"), b"user file").unwrap();
        fs::create_dir_all(root.join("foreign.dir")).unwrap();
        fs::write(root.join("foreign.dir").join("x.r1c"), b"not ours").unwrap();

        cache.clear_all().unwrap();
        assert_eq!(cache.stats().entries, 0);
        assert!(!root.join("layouts").exists());
        assert!(root.join("keep.txt").is_file());
        assert!(root.join("foreign.dir").join("x.r1c").is_file());

        cache.clear_all().unwrap();
        let missing = Cache::new(dir.path().join("missing"));
        missing.clear_all().unwrap();
    }

    #[test]
    fn compression_controls_header_and_roundtrip() {
        let dir = TempDir::new("compress");
        let src = source("s");
        let payload = b"ABABABABABABABABABABABABABABABABABABABABABABABABABAB".repeat(50);

        let compressed = Cache::new(dir.path().join("on")).with_compression(true);
        compressed.put("forms", "k", &src, &payload).unwrap();
        let on_path = compressed.entry_path("forms", "k").unwrap();
        let entry = compressed.read_entry("forms", "k").unwrap();
        assert!(entry.compressed);
        assert_eq!(entry.payload, payload);
        let on_len = fs::metadata(&on_path).unwrap().len();

        let raw = Cache::new(dir.path().join("off")).with_compression(false);
        raw.put("forms", "k", &src, &payload).unwrap();
        let off_path = raw.entry_path("forms", "k").unwrap();
        let raw_entry = raw.read_entry("forms", "k").unwrap();
        assert!(!raw_entry.compressed);
        assert_eq!(raw_entry.payload, payload);
        let off_len = fs::metadata(&off_path).unwrap().len();
        assert!(on_len < off_len, "on {} should be < off {}", on_len, off_len);

        let bytes = fs::read(&on_path).unwrap();
        let flags = u16::from_le_bytes([bytes[10], bytes[11]]);
        assert_eq!(flags & FLAG_COMPRESSED, FLAG_COMPRESSED);

        // Readers honour the header flag regardless of their own setting.
        let reader_off = Cache::new(dir.path().join("on")).with_compression(false);
        assert_eq!(reader_off.get("forms", "k", &src), Some(payload.clone()));
        let reader_on = Cache::new(dir.path().join("off")).with_compression(true);
        assert_eq!(reader_on.get("forms", "k", &src), Some(payload.clone()));

        // Tiny payloads stay raw even with compression enabled.
        let small = Cache::new(dir.path().join("small")).with_compression(true);
        small.put("raw", "k", &src, b"x").unwrap();
        assert!(!small.read_entry("raw", "k").unwrap().compressed);

        // Corrupt compressed stream -> checksum or inflate failure -> None.
        let mut bad = bytes.clone();
        let last = bad.len() - 1;
        bad[last] ^= 0x01;
        fs::write(&on_path, &bad).unwrap();
        assert_eq!(compressed.get("forms", "k", &src), None);
    }

    #[test]
    fn concurrent_puts_and_gets() {
        let dir = TempDir::new("concurrent");
        let cache = Arc::new(
            Cache::new(dir.path())
                .with_compression(true)
                .with_max_entries(0)
                .with_max_bytes(0),
        );
        let src = source("s");
        let mut handles = Vec::new();
        for t in 0..8u32 {
            let cache = Arc::clone(&cache);
            let src = src.clone();
            handles.push(thread::spawn(move || {
                for i in 0..25u32 {
                    let key = format!("t{}-k{}", t, i);
                    let payload = vec![(t * 31 + i) as u8; 512 + (i as usize) * 7];
                    cache.put("forms", &key, &src, &payload).unwrap();
                    assert_eq!(cache.get("forms", &key, &src), Some(payload));
                }
            }));
        }
        for t in 0..4u32 {
            let cache = Arc::clone(&cache);
            let src = src.clone();
            handles.push(thread::spawn(move || {
                for i in 0..30u32 {
                    let payload = format!("shared-{}-{}", t, i).into_bytes();
                    cache.put("forms", "shared", &src, &payload).unwrap();
                    let got = cache.get("forms", "shared", &src).unwrap();
                    assert!(got.starts_with(b"shared-"));
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        let stats = cache.stats();
        assert_eq!(stats.entries, 8 * 25 + 1);
        for namespace in stats.namespaces.keys() {
            let ns_dir = cache.namespace_dir(namespace).unwrap();
            for name in dir_names(&ns_dir) {
                assert!(
                    !name.starts_with(CACHE_TEMP_PREFIX),
                    "temp file left: {}",
                    name
                );
            }
        }
    }

    #[test]
    fn key_traversal_and_namespace_safety() {
        let dir = TempDir::new("traversal");
        let root = dir.path().join("cache");
        let cache = Cache::new(&root).with_compression(false);
        let src = source("s");

        for namespace in [
            "",
            "..",
            ".",
            "../forms",
            "forms/sub",
            "forms\\sub",
            "a b",
            "a.b",
            "forms\0",
            "форм",
        ] {
            assert!(
                !is_valid_namespace(namespace),
                "namespace should be rejected: {:?}",
                namespace
            );
            assert!(cache.entry_path(namespace, "k").is_none());
            assert!(cache.put(namespace, "k", &src, b"x").is_err());
            assert!(cache.get(namespace, "k", &src).is_none());
            assert!(!cache.contains(namespace, "k"));
            assert!(!cache.remove(namespace, "k"));
            assert!(cache.clear_namespace(namespace).is_err());
        }
        let long_namespace = "a".repeat(MAX_NAMESPACE_LEN + 1);
        assert!(!is_valid_namespace(&long_namespace));
        assert!(is_valid_namespace("forms"));
        assert!(is_valid_namespace("layouts"));
        assert!(is_valid_namespace("raw"));
        assert!(is_valid_namespace("raw-cache_2"));

        let long_key = "k".repeat(MAX_KEY_LEN + 1);
        let hostile_keys = vec![
            "../../evil".to_string(),
            "..\\..\\evil".to_string(),
            "a/b/c".to_string(),
            "C:\\Windows\\system32".to_string(),
            "\0".to_string(),
            "ключ/../x".to_string(),
            "k".repeat(4096),
        ];
        for key in &hostile_keys {
            let path = cache.entry_path("forms", key).unwrap();
            let rel = path.strip_prefix(&root).unwrap();
            assert_eq!(rel.components().count(), 2);
            assert!(path.starts_with(root.join("forms")));
            let file_name = path.file_name().unwrap().to_str().unwrap();
            assert_eq!(file_name, format!("{}.r1c", key_digest(key)));
            assert!(file_name[..16].bytes().all(|b| b.is_ascii_hexdigit()));
            cache.put("forms", key, &src, key.as_bytes()).unwrap();
            assert_eq!(cache.get("forms", key, &src), Some(key.as_bytes().to_vec()));
        }
        assert!(cache.entry_path("forms", "").is_none());
        assert!(cache.put("forms", "", &src, b"x").is_err());
        assert!(cache.get("forms", "", &src).is_none());
        assert!(cache.entry_path("forms", &long_key).is_none());
        assert!(cache.put("forms", &long_key, &src, b"x").is_err());

        // Nothing escaped the cache root (the TempDir contains only "cache").
        assert!(!dir.path().join("evil").exists());
        let top: Vec<String> = dir_names(dir.path());
        assert_eq!(top, vec!["cache".to_string()]);
        let root_children = dir_names(&root);
        assert_eq!(root_children, vec!["forms".to_string()]);
    }

    #[test]
    fn cache_dir_for_and_settings_integration() {
        let dir = TempDir::new("storage");
        let base = dir.path().join("Base.1CD");
        fs::write(&base, b"fake base").unwrap();
        let settings = StorageSettings {
            cache_dir: dir.path().join("root"),
            cache_compression: false,
            cache_max_mb: 1,
            ..StorageSettings::default()
        };
        let expected_root = settings.cache_dir_for(&base);
        assert!(expected_root.starts_with(dir.path().join("root")));
        assert!(!expected_root.exists());
        assert_eq!(
            expected_root.file_name().unwrap().to_str().unwrap(),
            crate::startup::base_hash(&base)
        );

        let cache = Cache::for_base_with_settings(&base, &settings);
        assert_eq!(cache.root(), expected_root.as_path());
        assert!(!cache.policy().compression);
        assert_eq!(cache.policy().max_bytes, MIB);
        let src = SourceFingerprint::from_path(&base).unwrap();
        cache.put("forms", "k", &src, b"data").unwrap();
        assert_eq!(cache.get("forms", "k", &src), Some(b"data".to_vec()));
        assert!(cache
            .entry_path("forms", "k")
            .unwrap()
            .starts_with(&expected_root));

        let explicit = dir.path().join("explicit");
        let cache2 = Cache::with_settings(&explicit, &settings);
        assert_eq!(cache2.root(), explicit.as_path());

        let default = Cache::new(dir.path().join("default"));
        assert_eq!(
            default.policy().max_bytes,
            storage::DEFAULT_CACHE_MAX_MB * MIB
        );
        assert!(default.policy().compression);
        assert_eq!(default.policy().max_entries, 0);
        assert_eq!(default.policy().max_age, None);

        let mut unlimited_settings = settings.clone();
        unlimited_settings.cache_compression = true;
        unlimited_settings.cache_max_mb = 0;
        let cache3 = Cache::with_settings(dir.path().join("unlimited"), &unlimited_settings);
        assert!(cache3.policy().compression);
        assert_eq!(cache3.policy().max_bytes, 0);
    }

    #[test]
    fn for_base_uses_global_storage_settings() {
        let dir = TempDir::new("for-base");
        let base = dir.path().join("Base.1CD");
        fs::write(&base, b"fake base").unwrap();

        let _guard = storage::GLOBAL_SETTINGS_TEST_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let previous = storage::storage_settings();
        let settings = StorageSettings {
            cache_dir: dir.path().join("global-root"),
            cache_compression: false,
            cache_max_mb: 7,
            page_cache_mb: 2,
            ..StorageSettings::default()
        };
        storage::set_storage_settings(settings.clone());

        let cache = Cache::for_base(&base);
        assert_eq!(cache.root(), settings.cache_dir_for(&base).as_path());
        assert_eq!(
            cache.root().file_name().unwrap().to_str().unwrap(),
            crate::startup::base_hash(&base)
        );
        assert!(!cache.policy().compression);
        assert_eq!(cache.policy().max_bytes, 7 * MIB);
        assert_eq!(cache.policy().max_entries, 0);
        assert_eq!(cache.policy().max_age, None);
        // Global settings are also visible through the effective helpers.
        assert_eq!(storage::effective_page_cache_bytes(), 2 * MIB);
        assert_eq!(storage::cache_dir_for(&base), settings.cache_dir_for(&base));

        // Writes land under the configured per-base root, uncompressed.
        let src = SourceFingerprint::from_path(&base).unwrap();
        cache.put("forms", "k", &src, b"payload").unwrap();
        let path = cache.entry_path("forms", "k").unwrap();
        assert!(path.starts_with(settings.cache_dir_for(&base)));
        let entry = cache.read_entry("forms", "k").unwrap();
        assert!(!entry.compressed);
        assert_eq!(entry.payload, b"payload");

        storage::set_storage_settings(previous);
    }

    #[test]
    fn settings_limits_clamp_disk_budget_and_prune_under_pressure() {
        use super::super::storage::StorageMode;
        let dir = TempDir::new("limits");
        let src = source("s");

        // cache_max_mb is clamped by the memory limit (L/4) and 0 becomes L/4.
        let mut settings = StorageSettings {
            mode: StorageMode::Hybrid,
            memory_limit_mb: 1024,
            cache_max_mb: 512,
            cache_dir: dir.path().join("root"),
            ..StorageSettings::default()
        };
        let cache = Cache::with_settings(dir.path().join("clamped"), &settings);
        assert_eq!(cache.policy().max_bytes, 256 * MIB);
        settings.cache_max_mb = 64;
        let small = Cache::with_settings(dir.path().join("small"), &settings);
        assert_eq!(small.policy().max_bytes, 64 * MIB);
        settings.cache_max_mb = 0;
        let derived = Cache::with_settings(dir.path().join("derived"), &settings);
        assert_eq!(derived.policy().max_bytes, 256 * MIB);
        settings.memory_limit_mb = 0;
        let unlimited = Cache::with_settings(dir.path().join("unlimited"), &settings);
        assert_eq!(unlimited.policy().max_bytes, 0);

        // Soft limit pressure (limit 1 MiB below the test process RSS) prunes
        // to 3/4 of the 1 MiB budget; hard limit prunes to 1/2.
        let soft_settings = StorageSettings {
            mode: StorageMode::Hybrid,
            memory_limit_mb: 1,
            memory_hard_limit_mb: 0,
            cache_max_mb: 1,
            cache_compression: false,
            cache_dir: dir.path().join("pressure"),
            ..StorageSettings::default()
        };
        let soft = Cache::with_settings(dir.path().join("soft"), &soft_settings);
        assert_eq!(soft.memory_pressure(), storage::MemoryPressure::SoftLimit);
        let payload = vec![b'a'; 300_000];
        for i in 0..3 {
            soft.put("forms", &format!("k{}", i), &src, &payload).unwrap();
        }
        let bytes_after_soft = soft.stats().bytes;
        assert!(
            bytes_after_soft <= (MIB * 3 / 4),
            "soft target exceeded: {}",
            bytes_after_soft
        );
        assert_eq!(soft.stats().entries, 2, "600 KB of 3 entries fits 768 KB");

        let hard_settings = StorageSettings {
            memory_limit_mb: 0,
            memory_hard_limit_mb: 1,
            cache_max_mb: 1,
            cache_compression: false,
            ..soft_settings.clone()
        };
        let hard = Cache::with_settings(dir.path().join("hard"), &hard_settings);
        assert_eq!(hard.memory_pressure(), storage::MemoryPressure::HardLimit);
        for i in 0..2 {
            hard.put("forms", &format!("k{}", i), &src, &payload).unwrap();
        }
        let bytes_after_hard = hard.stats().bytes;
        assert!(
            bytes_after_hard <= MIB / 2,
            "hard target exceeded: {}",
            bytes_after_hard
        );
        assert_eq!(hard.stats().entries, 1, "600 KB of 2 entries exceeds 512 KB");
        assert!(hard.contains("forms", "k1"), "newest entry is kept");

        // Explicit-policy caches never react to memory limits.
        let explicit = Cache::new(dir.path().join("explicit")).with_compression(false);
        assert_eq!(explicit.memory_pressure(), storage::MemoryPressure::Ok);

        // Warm over-budget cache: a fresh instance counts existing entries on
        // its first put and prunes them down instead of growing unbounded.
        let warm_root = dir.path().join("warm");
        let unlimited_warm = Cache::new(&warm_root).with_compression(false);
        for i in 0..5u64 {
            let key = format!("old{}", i);
            unlimited_warm
                .put("forms", &key, &src, &payload)
                .unwrap();
            let path = unlimited_warm.entry_path("forms", &key).unwrap();
            set_mtime(&path, UNIX_EPOCH + Duration::from_secs(1_000 + i));
        }
        assert_eq!(unlimited_warm.stats().entries, 5);
        let warm = Cache::with_settings(&warm_root, &soft_settings);
        warm.put("forms", "new", &src, &payload).unwrap();
        let warm_stats = warm.stats();
        assert!(
            warm_stats.bytes <= (MIB * 3 / 4),
            "warm bytes: {}",
            warm_stats.bytes
        );
        assert!(warm_stats.entries <= 3, "warm entries: {}", warm_stats.entries);
        assert!(warm.contains("forms", "new"));
    }

    #[test]
    fn stats_and_prune_ignore_foreign_files() {
        let dir = TempDir::new("foreign");
        let root = dir.path().join("cache");
        let cache = Cache::new(&root).with_compression(false);
        let src = source("s");
        cache.put("forms", "k", &src, b"data").unwrap();
        let forms_dir = root.join("forms");
        fs::write(forms_dir.join("junk.txt"), b"junk").unwrap();
        fs::write(forms_dir.join(".tmp-fresh"), b"fresh temp").unwrap();
        fs::write(forms_dir.join("not-a-digest.r1c"), b"foreign").unwrap();
        fs::create_dir_all(root.join("foreign.dir")).unwrap();
        fs::write(
            root.join("foreign.dir").join("0000000000000000.r1c"),
            b"foreign",
        )
        .unwrap();

        let stats = cache.stats();
        assert_eq!(stats.entries, 1);
        assert_eq!(stats.namespaces.len(), 1);
        assert_eq!(stats.namespaces.get("forms").unwrap().entries, 1);

        // Fresh temp files are not removed; foreign files are preserved.
        let report = cache.prune().unwrap();
        assert_eq!(report.removed_temp_files, 0);
        assert!(forms_dir.join(".tmp-fresh").is_file());
        assert!(forms_dir.join("junk.txt").is_file());
        assert!(root
            .join("foreign.dir")
            .join("0000000000000000.r1c")
            .is_file());

        // Stale temp files are cleaned up.
        let stale = forms_dir.join(".tmp-stale");
        fs::write(&stale, b"old temp").unwrap();
        set_mtime(
            &stale,
            SystemTime::now() - Duration::from_secs(2 * 60 * 60),
        );
        let report = cache.prune().unwrap();
        assert_eq!(report.removed_temp_files, 1);
        assert!(!stale.exists());
    }
}
