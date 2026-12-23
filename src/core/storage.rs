//! Storage and memory-limit settings (W27-5).
//!
//! Defines the process-wide storage policy used by future caching layers
//! (1CD page cache, raw-table cache, forms disk cache, snapshots):
//!
//! * [`StorageMode`] — `auto` | `memory` | `hybrid` | `disk`;
//! * [`StorageSettings`] — limits, cache sizes, cache directory, flags;
//! * parsing from environment variables and an optional INI file;
//! * a global accessor ([`storage_settings`] / [`set_storage_settings`]) and
//!   helpers for cache directories, effective cache sizes and memory pressure
//!   checks.
//!
//! ## Environment variables
//!
//! | Variable | Meaning | Default |
//! |---|---|---|
//! | `REMOVE1C_STORAGE_MODE` | `auto`, `memory`, `hybrid`, `disk` | `auto` |
//! | `REMOVE1C_MEMORY_LIMIT_MB` | soft RSS limit in MiB, `0` = unlimited/auto | `0` |
//! | `REMOVE1C_MEMORY_HARD_LIMIT_MB` | hard RSS limit in MiB, `0` = unlimited | `0` |
//! | `REMOVE1C_PAGE_CACHE_MB` | 1CD page cache size in MiB (`0` disables) | `64` |
//! | `REMOVE1C_RAW_CACHE_MB` | raw-table decode cache in MiB (`0` disables) | `128` |
//! | `REMOVE1C_CACHE_DIR` | root directory for per-base disk caches | `%LOCALAPPDATA%\remove-1c\cache` (fallback `%TEMP%\remove-1c\cache`) |
//! | `REMOVE1C_FORMS_CACHE` | `1/0`, `true/false`, `yes/no`, `on/off` | `true` |
//! | `REMOVE1C_CACHE_COMPRESSION` | compress disk-cache entries | `true` |
//! | `REMOVE1C_CACHE_MAX_MB` | per-base disk-cache size limit in MiB (`0` = unlimited) | `512` |
//! | `REMOVE1C_CONFIG` | explicit INI file path (optional) | `%APPDATA%\remove-1c\storage.ini` if it exists |
//!
//! Numbers may carry an optional `m`/`mb` suffix (`256`, `256m`, `256MB`).
//! Invalid values:
//! * [`StorageSettings::from_env`] / [`StorageSettings::from_source`] return a
//!   clear `Err` naming the variable/line;
//! * [`StorageSettings::from_env_with_fallback`] (used by the global lazy
//!   loader) keeps the default for the offending field and returns warnings;
//! * the global loader prints warnings to stderr once.
//!
//! ## INI file format
//!
//! ```ini
//! [storage]
//! mode = hybrid
//! page_cache_mb = 64
//! raw_cache_mb = 128
//! cache_dir = C:\Users\me\AppData\Local\remove-1c\cache
//! forms_cache = true
//! cache_compression = true
//! cache_max_mb = 512
//!
//! [memory]
//! limit_mb = 0
//! hard_limit_mb = 0
//! ```
//!
//! Precedence: defaults < INI file < environment variables. Unknown keys and
//! sections are ignored; `;`/`#` start comment lines.

use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

use super::mem::{memory_counters, MIB};

/// Environment variables recognised by [`StorageSettings`].
pub const ENV_KEYS: [&str; 9] = [
    "REMOVE1C_STORAGE_MODE",
    "REMOVE1C_MEMORY_LIMIT_MB",
    "REMOVE1C_MEMORY_HARD_LIMIT_MB",
    "REMOVE1C_PAGE_CACHE_MB",
    "REMOVE1C_RAW_CACHE_MB",
    "REMOVE1C_CACHE_DIR",
    "REMOVE1C_FORMS_CACHE",
    "REMOVE1C_CACHE_COMPRESSION",
    "REMOVE1C_CACHE_MAX_MB",
];

/// Default 1CD page cache size in MiB.
pub const DEFAULT_PAGE_CACHE_MB: u64 = 64;
/// Default raw-table cache size in MiB.
pub const DEFAULT_RAW_CACHE_MB: u64 = 128;
/// Default per-base disk cache size limit in MiB (`0` = unlimited).
pub const DEFAULT_CACHE_MAX_MB: u64 = 512;

/// Overall storage/memory strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageMode {
    /// Choose automatically: [`StorageMode::Hybrid`] when any memory limit is
    /// configured, otherwise [`StorageMode::Memory`].
    Auto,
    /// Keep all decoded data in RAM (no disk cache / eviction).
    Memory,
    /// Keep data in RAM up to the soft limit; evict/persist overflow to the
    /// per-base disk cache.
    Hybrid,
    /// Read from disk on demand; keep only bounded caches in RAM.
    Disk,
}

impl StorageMode {
    /// Canonical lowercase name (`auto`, `memory`, `hybrid`, `disk`).
    pub fn as_str(self) -> &'static str {
        match self {
            StorageMode::Auto => "auto",
            StorageMode::Memory => "memory",
            StorageMode::Hybrid => "hybrid",
            StorageMode::Disk => "disk",
        }
    }

    /// Parse a mode name (case-insensitive, whitespace tolerated).
    pub fn parse(value: &str) -> Result<StorageMode, String> {
        let v = value.trim().to_ascii_lowercase();
        match v.as_str() {
            "auto" => Ok(StorageMode::Auto),
            "memory" => Ok(StorageMode::Memory),
            "hybrid" => Ok(StorageMode::Hybrid),
            "disk" => Ok(StorageMode::Disk),
            other => Err(format!(
                "invalid storage mode '{}': expected auto, memory, hybrid or disk",
                other
            )),
        }
    }

    /// True for [`StorageMode::Disk`].
    pub fn is_disk(self) -> bool {
        matches!(self, StorageMode::Disk)
    }
}

/// Memory pressure level derived from RSS and configured limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryPressure {
    /// Below soft/hard limits (or limits unset).
    Ok,
    /// RSS reached the soft limit: caches should evict/persist to disk.
    SoftLimit,
    /// RSS reached the hard limit: callers must free memory / refuse new
    /// allocations with a clear error.
    HardLimit,
}

/// Snapshot of process memory and effective limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryStatus {
    pub current_rss_bytes: u64,
    pub peak_rss_bytes: u64,
    /// Soft limit in bytes (`0` = unset/unlimited).
    pub soft_limit_bytes: u64,
    /// Hard limit in bytes (`0` = unset/unlimited).
    pub hard_limit_bytes: u64,
    /// Effective 1CD page cache size in bytes.
    pub page_cache_bytes: u64,
    /// Effective raw-table cache size in bytes.
    pub raw_cache_bytes: u64,
    pub pressure: MemoryPressure,
}

impl MemoryStatus {
    /// One-line human-readable summary.
    pub fn summary(&self) -> String {
        format!(
            "rss={:.1}MB peak={:.1}MB soft_limit={} hard_limit={} pressure={:?} page_cache={:.1}MB raw_cache={:.1}MB",
            self.current_rss_bytes as f64 / MIB as f64,
            self.peak_rss_bytes as f64 / MIB as f64,
            if self.soft_limit_bytes == 0 {
                "unlimited".to_string()
            } else {
                format!("{}MB", self.soft_limit_bytes / MIB)
            },
            if self.hard_limit_bytes == 0 {
                "unlimited".to_string()
            } else {
                format!("{}MB", self.hard_limit_bytes / MIB)
            },
            self.pressure,
            self.page_cache_bytes as f64 / MIB as f64,
            self.raw_cache_bytes as f64 / MIB as f64,
        )
    }
}

/// Storage and memory settings (see module docs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageSettings {
    pub mode: StorageMode,
    /// Soft RSS limit in MiB; `0` means unlimited/auto (no soft limit).
    pub memory_limit_mb: u64,
    /// Hard RSS limit in MiB; `0` means unlimited.
    pub memory_hard_limit_mb: u64,
    /// 1CD page cache budget in MiB; `0` disables the cache.
    pub page_cache_mb: u64,
    /// Raw-table decode cache budget in MiB; `0` disables the cache.
    pub raw_cache_mb: u64,
    /// Root directory for per-base cache subdirectories.
    pub cache_dir: PathBuf,
    /// Allow the forms/layout disk cache.
    pub forms_cache: bool,
    /// Compress disk-cache entries (when a cache layer supports it).
    pub cache_compression: bool,
    /// Per-base disk cache size limit in MiB; `0` means unlimited.
    pub cache_max_mb: u64,
}

impl Default for StorageSettings {
    fn default() -> Self {
        StorageSettings {
            mode: StorageMode::Auto,
            memory_limit_mb: 0,
            memory_hard_limit_mb: 0,
            page_cache_mb: DEFAULT_PAGE_CACHE_MB,
            raw_cache_mb: DEFAULT_RAW_CACHE_MB,
            cache_dir: default_cache_root(),
            forms_cache: true,
            cache_compression: true,
            cache_max_mb: DEFAULT_CACHE_MAX_MB,
        }
    }
}

/// Default cache root: `%LOCALAPPDATA%\remove-1c\cache`, fallback
/// `%HOME%/.local/share/remove-1c/cache`, fallback `<temp>/remove-1c/cache`.
pub fn default_cache_root() -> PathBuf {
    fn env_nonempty(name: &str) -> Option<String> {
        std::env::var(name)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }
    if let Some(local) = env_nonempty("LOCALAPPDATA") {
        PathBuf::from(local).join("remove-1c").join("cache")
    } else if let Some(home) = env_nonempty("HOME") {
        PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("remove-1c")
            .join("cache")
    } else {
        std::env::temp_dir().join("remove-1c").join("cache")
    }
}

/// Default optional INI file: `%APPDATA%\remove-1c\storage.ini`.
pub fn default_config_path() -> Option<PathBuf> {
    let appdata = std::env::var("APPDATA").ok().filter(|v| !v.trim().is_empty());
    appdata.map(|a| PathBuf::from(a).join("remove-1c").join("storage.ini"))
}

fn resolve_ini_path(explicit: Option<&str>, default: Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(path) = explicit.map(str::trim).filter(|p| !p.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    default.ok_or_else(|| {
        "cannot resolve storage INI path: APPDATA is not set; set REMOVE1C_CONFIG".to_string()
    })
}

/// Path where the GUI saves settings: `REMOVE1C_CONFIG` when set and
/// non-empty, otherwise `%APPDATA%\remove-1c\storage.ini`.
pub fn ini_path() -> Result<PathBuf, String> {
    let explicit = std::env::var("REMOVE1C_CONFIG").ok();
    resolve_ini_path(explicit.as_deref(), default_config_path())
}

/// Atomically write `settings` as INI to `path`.
///
/// Creates missing parent directories, writes a temporary file next to the
/// target, flushes it and renames it into place. Invalid settings are rejected
/// before anything is written.
pub fn save_ini_file(settings: &StorageSettings, path: &Path) -> Result<(), String> {
    settings.validate()?;
    if path.as_os_str().is_empty() {
        return Err("storage INI path must not be empty".to_string());
    }
    let text = settings.to_ini_string();
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if parent != Path::new(".") {
        std::fs::create_dir_all(parent).map_err(|e| {
            format!(
                "cannot create directory '{}': {}",
                parent.display(),
                e
            )
        })?;
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("storage.ini");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = parent.join(format!(
        ".{}.{}.{}.tmp",
        file_name,
        std::process::id(),
        nanos
    ));
    let write_result = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_result {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("cannot write '{}': {}", path.display(), e));
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("cannot replace '{}': {}", path.display(), e));
    }
    Ok(())
}

fn parse_mb(value: &str) -> Result<u64, String> {
    let trimmed = value.trim();
    let lower = trimmed.to_ascii_lowercase();
    let num = if let Some(s) = lower.strip_suffix("mb") {
        s
    } else if let Some(s) = lower.strip_suffix('m') {
        s
    } else {
        lower.as_str()
    }
    .trim();
    if num.is_empty() {
        return Err(format!("empty number of megabytes (got '{}')", value));
    }
    num.parse::<u64>().map_err(|_| {
        format!(
            "invalid number of megabytes '{}': expected a non-negative integer (optionally followed by m/mb)",
            value
        )
    })
}

fn parse_bool(value: &str) -> Result<bool, String> {
    let v = value.trim().to_ascii_lowercase();
    match v.as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(format!(
            "invalid boolean '{}': expected 1/0, true/false, yes/no or on/off",
            value
        )),
    }
}

impl StorageSettings {
    /// Defaults with the given cache dir (used by tests/CLI).
    pub fn with_cache_dir(cache_dir: impl Into<PathBuf>) -> Self {
        StorageSettings {
            cache_dir: cache_dir.into(),
            ..StorageSettings::default()
        }
    }

    /// Check cross-field constraints (hard limit must not be below the soft
    /// limit when both are set).
    pub fn validate(&self) -> Result<(), String> {
        if self.memory_hard_limit_mb > 0
            && self.memory_limit_mb > 0
            && self.memory_hard_limit_mb < self.memory_limit_mb
        {
            return Err(format!(
                "REMOVE1C_MEMORY_HARD_LIMIT_MB ({}) must be >= REMOVE1C_MEMORY_LIMIT_MB ({})",
                self.memory_hard_limit_mb, self.memory_limit_mb
            ));
        }
        if self.cache_dir.as_os_str().is_empty() {
            return Err("REMOVE1C_CACHE_DIR: cache directory must not be empty".to_string());
        }
        Ok(())
    }

    /// Apply one key/value pair (env or INI naming) to `self`.
    fn apply_key(&mut self, key: &str, value: &str, context: &str) -> Result<(), String> {
        let k = key.trim().to_ascii_lowercase();
        let err = |e: String| format!("{}: {}", context, e);
        match k.as_str() {
            "remove1c_storage_mode" | "mode" | "storage.mode" | "storage_mode" => {
                self.mode = StorageMode::parse(value).map_err(err)?;
            }
            "remove1c_memory_limit_mb"
            | "memory_limit_mb"
            | "limit_mb"
            | "memory.limit_mb" => {
                self.memory_limit_mb = parse_mb(value).map_err(err)?;
            }
            "remove1c_memory_hard_limit_mb"
            | "memory_hard_limit_mb"
            | "hard_limit_mb"
            | "memory.hard_limit_mb" => {
                self.memory_hard_limit_mb = parse_mb(value).map_err(err)?;
            }
            "remove1c_page_cache_mb" | "page_cache_mb" | "storage.page_cache_mb" => {
                self.page_cache_mb = parse_mb(value).map_err(err)?;
            }
            "remove1c_raw_cache_mb" | "raw_cache_mb" | "storage.raw_cache_mb" => {
                self.raw_cache_mb = parse_mb(value).map_err(err)?;
            }
            "remove1c_cache_dir" | "cache_dir" | "storage.cache_dir" => {
                let v = value.trim();
                let v = v
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .unwrap_or(v);
                if !v.is_empty() {
                    self.cache_dir = PathBuf::from(v);
                }
            }
            "remove1c_forms_cache" | "forms_cache" | "storage.forms_cache" => {
                self.forms_cache = parse_bool(value).map_err(err)?;
            }
            "remove1c_cache_compression"
            | "cache_compression"
            | "storage.cache_compression" => {
                self.cache_compression = parse_bool(value).map_err(err)?;
            }
            "remove1c_cache_max_mb" | "cache_max_mb" | "storage.cache_max_mb" => {
                self.cache_max_mb = parse_mb(value).map_err(err)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Parse an INI file into `self` (leaves unset fields untouched). Unknown
    /// keys/sections are ignored; invalid values return an error with the line
    /// number.
    pub fn apply_ini_str(&mut self, text: &str) -> Result<(), String> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        for (idx, raw_line) in text.lines().enumerate() {
            let line_no = idx + 1;
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                continue; // section header; keys are matched globally
            }
            let Some((key, value)) = line.split_once('=') else {
                return Err(format!(
                    "INI line {}: expected key=value, got '{}'",
                    line_no, line
                ));
            };
            let context = format!("INI line {} key '{}'", line_no, key.trim());
            self.apply_key(key.trim(), value.trim(), &context)?;
        }
        Ok(())
    }

    /// Parse INI text on top of defaults.
    pub fn from_ini_str(text: &str) -> Result<StorageSettings, String> {
        let mut s = StorageSettings::default();
        s.apply_ini_str(text)?;
        s.validate()?;
        Ok(s)
    }

    /// Render settings as INI text (round-trips with [`Self::from_ini_str`]).
    pub fn to_ini_string(&self) -> String {
        let mut out = String::new();
        out.push_str("[storage]\n");
        out.push_str(&format!("mode = {}\n", self.mode.as_str()));
        out.push_str(&format!("page_cache_mb = {}\n", self.page_cache_mb));
        out.push_str(&format!("raw_cache_mb = {}\n", self.raw_cache_mb));
        out.push_str(&format!("cache_dir = {}\n", self.cache_dir.display()));
        out.push_str(&format!("forms_cache = {}\n", self.forms_cache));
        out.push_str(&format!(
            "cache_compression = {}\n",
            self.cache_compression
        ));
        out.push_str(&format!("cache_max_mb = {}\n", self.cache_max_mb));
        out.push_str("[memory]\n");
        out.push_str(&format!("limit_mb = {}\n", self.memory_limit_mb));
        out.push_str(&format!(
            "hard_limit_mb = {}\n",
            self.memory_hard_limit_mb
        ));
        out
    }

    /// Strict parse from an env-like lookup closure plus optional INI text.
    /// Precedence: defaults < INI < env. Empty env values are ignored.
    pub fn from_source<F: Fn(&str) -> Option<String>>(
        env: &F,
        ini_text: Option<&str>,
    ) -> Result<StorageSettings, String> {
        let mut s = StorageSettings::default();
        if let Some(text) = ini_text {
            s.apply_ini_str(text)?;
        }
        for key in ENV_KEYS {
            if let Some(value) = env(key) {
                if value.trim().is_empty() {
                    continue;
                }
                s.apply_key(key, &value, key)?;
            }
        }
        s.validate()?;
        Ok(s)
    }

    /// Strict parse from the process environment and optional INI file.
    ///
    /// INI file: `REMOVE1C_CONFIG` if set (must exist and be readable), else
    /// `%APPDATA%\remove-1c\storage.ini` if it exists.
    pub fn from_env() -> Result<StorageSettings, String> {
        let lookup = |k: &str| std::env::var(k).ok();
        let explicit = lookup("REMOVE1C_CONFIG")
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty());
        let ini_text = if let Some(path) = explicit {
            let text = std::fs::read_to_string(&path)
                .map_err(|e| format!("REMOVE1C_CONFIG: cannot read '{}': {}", path, e))?;
            Some(text)
        } else if let Some(path) = default_config_path() {
            if path.is_file() {
                Some(
                    std::fs::read_to_string(&path)
                        .map_err(|e| format!("cannot read '{}': {}", path.display(), e))?,
                )
            } else {
                None
            }
        } else {
            None
        };
        Self::from_source(&lookup, ini_text.as_deref())
    }

    /// Lenient parse from the process environment: invalid fields keep their
    /// default/previous value and are reported as warnings. Never fails.
    pub fn from_env_with_fallback() -> (StorageSettings, Vec<String>) {
        let lookup = |k: &str| std::env::var(k).ok();
        let mut warnings = Vec::new();
        let mut s = StorageSettings::default();
        let explicit = lookup("REMOVE1C_CONFIG")
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty());
        let ini_path = if let Some(p) = explicit {
            Some(PathBuf::from(p))
        } else {
            default_config_path().filter(|p| p.is_file())
        };
        if let Some(path) = ini_path {
            match std::fs::read_to_string(&path) {
                Ok(text) => {
                    if let Err(e) = s.apply_ini_str(&text) {
                        warnings.push(format!("{} (ignored: {})", e, path.display()));
                        s = StorageSettings::default();
                    }
                }
                Err(e) => warnings.push(format!("cannot read '{}': {}", path.display(), e)),
            }
        }
        for key in ENV_KEYS {
            let Some(value) = lookup(key) else { continue };
            if value.trim().is_empty() {
                continue;
            }
            if let Err(e) = s.apply_key(key, &value, key) {
                warnings.push(format!("{} (using previous value)", e));
            }
        }
        if let Err(e) = s.validate() {
            warnings.push(format!("{}; hard memory limit disabled", e));
            s.memory_hard_limit_mb = 0;
        }
        (s, warnings)
    }

    /// Parsed from INI file if it exists at `path` (helper for callers).
    pub fn from_ini_file(path: &Path) -> Result<StorageSettings, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read '{}': {}", path.display(), e))?;
        Self::from_ini_str(&text)
    }

    /// Mode actually used by cache layers: `Auto` resolves to `Hybrid` when
    /// any memory limit is configured, otherwise `Memory`.
    pub fn resolved_mode(&self) -> StorageMode {
        match self.mode {
            StorageMode::Auto => {
                if self.memory_limit_mb > 0 || self.memory_hard_limit_mb > 0 {
                    StorageMode::Hybrid
                } else {
                    StorageMode::Memory
                }
            }
            other => other,
        }
    }

    /// Soft memory limit in bytes (`0` = unlimited).
    pub fn memory_limit_bytes(&self) -> u64 {
        self.memory_limit_mb.saturating_mul(MIB)
    }

    /// Hard memory limit in bytes (`0` = unlimited).
    pub fn memory_hard_limit_bytes(&self) -> u64 {
        self.memory_hard_limit_mb.saturating_mul(MIB)
    }

    /// Effective 1CD page cache size in bytes.
    pub fn effective_page_cache_bytes(&self) -> u64 {
        self.page_cache_mb.saturating_mul(MIB)
    }

    /// Effective raw-table cache size in bytes.
    pub fn effective_raw_cache_bytes(&self) -> u64 {
        self.raw_cache_mb.saturating_mul(MIB)
    }

    /// Effective per-base disk cache size limit in bytes (`0` = unlimited).
    pub fn effective_cache_max_bytes(&self) -> u64 {
        self.cache_max_mb.saturating_mul(MIB)
    }

    /// Per-base cache directory: `<cache_dir>/<base_hash>`. Creates nothing.
    pub fn cache_dir_for(&self, base_path: &Path) -> PathBuf {
        self.cache_dir.join(crate::startup::base_hash(base_path))
    }

    /// Memory pressure for an explicit RSS value.
    pub fn pressure(&self, rss_bytes: u64) -> MemoryPressure {
        let hard = self.memory_hard_limit_bytes();
        if hard > 0 && rss_bytes >= hard {
            return MemoryPressure::HardLimit;
        }
        let soft = self.memory_limit_bytes();
        if soft > 0 && rss_bytes >= soft {
            return MemoryPressure::SoftLimit;
        }
        MemoryPressure::Ok
    }

    /// Memory status for an explicit `(rss, peak)` pair (pure, testable).
    pub fn memory_status_for(&self, rss_bytes: u64, peak_bytes: u64) -> MemoryStatus {
        MemoryStatus {
            current_rss_bytes: rss_bytes,
            peak_rss_bytes: peak_bytes.max(rss_bytes),
            soft_limit_bytes: self.memory_limit_bytes(),
            hard_limit_bytes: self.memory_hard_limit_bytes(),
            page_cache_bytes: self.effective_page_cache_bytes(),
            raw_cache_bytes: self.effective_raw_cache_bytes(),
            pressure: self.pressure(rss_bytes),
        }
    }

    /// Current process memory status under these settings.
    pub fn memory_status(&self) -> MemoryStatus {
        let (rss, peak) = memory_counters();
        self.memory_status_for(rss, peak)
    }

    /// Check the hard limit for an explicit RSS value. Returns a clear error
    /// when the hard limit is exceeded.
    pub fn check_memory(&self, rss_bytes: u64) -> Result<(), String> {
        match self.pressure(rss_bytes) {
            MemoryPressure::HardLimit => Err(format!(
                "жёсткий лимит памяти превышен: RSS {:.1} МБ >= REMOVE1C_MEMORY_HARD_LIMIT_MB={} МБ (process RSS {:.1} MB exceeds hard memory limit {} MB)",
                rss_bytes as f64 / MIB as f64,
                self.memory_hard_limit_mb,
                rss_bytes as f64 / MIB as f64,
                self.memory_hard_limit_mb
            )),
            _ => Ok(()),
        }
    }

    /// Enforcement helper for cache layers: reads current RSS, returns the
    /// status, or a clear error when the hard limit is reached.
    pub fn enforce_memory_limit(&self) -> Result<MemoryStatus, String> {
        let status = self.memory_status();
        self.check_memory(status.current_rss_bytes)?;
        Ok(status)
    }

    /// One-line settings summary for CLI/diagnostics.
    pub fn summary(&self) -> String {
        format!(
            "mode={} (effective={}) memory_limit_mb={} memory_hard_limit_mb={} page_cache_mb={} raw_cache_mb={} cache_dir={} forms_cache={} cache_compression={} cache_max_mb={}",
            self.mode.as_str(),
            self.resolved_mode().as_str(),
            self.memory_limit_mb,
            self.memory_hard_limit_mb,
            self.page_cache_mb,
            self.raw_cache_mb,
            self.cache_dir.display(),
            self.forms_cache,
            self.cache_compression,
            self.cache_max_mb
        )
    }
}

// ---------------------------------------------------------------------------
// Global accessors
// ---------------------------------------------------------------------------

static GLOBAL_SETTINGS: OnceLock<RwLock<StorageSettings>> = OnceLock::new();

/// Serializes tests that replace the process-global settings.
#[cfg(test)]
pub(crate) static GLOBAL_SETTINGS_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn global_cell() -> &'static RwLock<StorageSettings> {
    GLOBAL_SETTINGS.get_or_init(|| {
        let (settings, warnings) = StorageSettings::from_env_with_fallback();
        for warning in warnings {
            eprintln!("remove-1c: storage settings: {}", warning);
        }
        RwLock::new(settings)
    })
}

/// Current process-wide storage settings (lazily loaded from config/INI +
/// environment on first use).
pub fn storage_settings() -> StorageSettings {
    let guard = global_cell()
        .read()
        .unwrap_or_else(|poison| poison.into_inner());
    guard.clone()
}

/// Replace the global settings (used by startup init and tests).
pub fn set_storage_settings(settings: StorageSettings) {
    let mut guard = global_cell()
        .write()
        .unwrap_or_else(|poison| poison.into_inner());
    *guard = settings;
}

/// Mutate the global settings in place.
pub fn update_storage_settings<F: FnOnce(&mut StorageSettings)>(f: F) {
    let mut guard = global_cell()
        .write()
        .unwrap_or_else(|poison| poison.into_inner());
    f(&mut guard);
}

/// Run a closure with read access to the global settings (no clone).
pub fn with_storage_settings<R, F: FnOnce(&StorageSettings) -> R>(f: F) -> R {
    let guard = global_cell()
        .read()
        .unwrap_or_else(|poison| poison.into_inner());
    f(&guard)
}

/// Per-base cache directory using the current global settings.
pub fn cache_dir_for(base_path: &Path) -> PathBuf {
    with_storage_settings(|s| s.cache_dir_for(base_path))
}

/// Effective page cache size in bytes using the current global settings.
pub fn effective_page_cache_bytes() -> u64 {
    with_storage_settings(|s| s.effective_page_cache_bytes())
}

/// Effective raw-table cache size in bytes using the current global settings.
pub fn effective_raw_cache_bytes() -> u64 {
    with_storage_settings(|s| s.effective_raw_cache_bytes())
}

/// Memory status under the current global settings.
pub fn memory_status() -> MemoryStatus {
    with_storage_settings(|s| s.memory_status())
}

/// Enforcement helper under the current global settings: current status or a
/// clear error when the hard limit is exceeded.
pub fn check_memory_limit() -> Result<MemoryStatus, String> {
    with_storage_settings(|s| s.enforce_memory_limit())
}

/// Effective storage mode under the current global settings.
pub fn effective_storage_mode() -> StorageMode {
    with_storage_settings(|s| s.resolved_mode())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "remove1c-storage-test-{}-{}-{}",
            tag,
            std::process::id(),
            nanos
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn lookup_from(pairs: Vec<(&str, &str)>) -> impl Fn(&str) -> Option<String> {
        let map: std::collections::HashMap<String, String> = pairs
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |key: &str| map.get(key).cloned()
    }

    #[test]
    fn defaults_are_documented_values() {
        let s = StorageSettings::default();
        assert_eq!(s.mode, StorageMode::Auto);
        assert_eq!(s.memory_limit_mb, 0);
        assert_eq!(s.memory_hard_limit_mb, 0);
        assert_eq!(s.page_cache_mb, 64);
        assert_eq!(s.raw_cache_mb, 128);
        assert!(s.forms_cache);
        assert!(s.cache_compression);
        assert_eq!(s.cache_max_mb, 512);
        assert!(s.cache_dir.ends_with("remove-1c\\cache") || s.cache_dir.ends_with("remove-1c/cache"));
        assert!(s.validate().is_ok());
        assert_eq!(s.resolved_mode(), StorageMode::Memory);
        assert_eq!(s.effective_page_cache_bytes(), 64 * MIB);
        assert_eq!(s.effective_raw_cache_bytes(), 128 * MIB);
        assert_eq!(s.effective_cache_max_bytes(), 512 * MIB);
    }

    #[test]
    fn mode_parsing_and_aliases() {
        assert_eq!(StorageMode::parse("auto").unwrap(), StorageMode::Auto);
        assert_eq!(StorageMode::parse(" MEMORY ").unwrap(), StorageMode::Memory);
        assert_eq!(StorageMode::parse("Hybrid").unwrap(), StorageMode::Hybrid);
        assert_eq!(StorageMode::parse("disk").unwrap(), StorageMode::Disk);
        assert!(StorageMode::parse("ram").is_err());
        assert!(StorageMode::parse("").is_err());
        let err = StorageMode::parse("bogus").unwrap_err();
        assert!(err.contains("bogus") && err.contains("auto, memory, hybrid or disk"));
        assert_eq!(StorageMode::Auto.as_str(), "auto");
        assert_eq!(StorageMode::Memory.as_str(), "memory");
        assert_eq!(StorageMode::Hybrid.as_str(), "hybrid");
        assert_eq!(StorageMode::Disk.as_str(), "disk");
        assert!(StorageMode::Disk.is_disk());
        assert!(!StorageMode::Hybrid.is_disk());
    }

    #[test]
    fn env_parsing_all_vars() {
        let dir = temp_dir("env");
        let dir_s = dir.to_string_lossy().to_string();
        let lookup = lookup_from(vec![
            ("REMOVE1C_STORAGE_MODE", "HYBRID"),
            ("REMOVE1C_MEMORY_LIMIT_MB", "512"),
            ("REMOVE1C_MEMORY_HARD_LIMIT_MB", "1024"),
            ("REMOVE1C_PAGE_CACHE_MB", "32"),
            ("REMOVE1C_RAW_CACHE_MB", "256"),
            ("REMOVE1C_CACHE_DIR", &dir_s),
            ("REMOVE1C_FORMS_CACHE", "0"),
            ("REMOVE1C_CACHE_COMPRESSION", "false"),
            ("REMOVE1C_CACHE_MAX_MB", "64"),
        ]);
        let s = StorageSettings::from_source(&lookup, None).unwrap();
        assert_eq!(s.mode, StorageMode::Hybrid);
        assert_eq!(s.memory_limit_mb, 512);
        assert_eq!(s.memory_hard_limit_mb, 1024);
        assert_eq!(s.page_cache_mb, 32);
        assert_eq!(s.raw_cache_mb, 256);
        assert_eq!(s.cache_dir, dir);
        assert!(!s.forms_cache);
        assert!(!s.cache_compression);
        assert_eq!(s.cache_max_mb, 64);
        assert_eq!(s.resolved_mode(), StorageMode::Hybrid);
        assert_eq!(s.memory_limit_bytes(), 512 * MIB);
        assert_eq!(s.memory_hard_limit_bytes(), 1024 * MIB);
        assert_eq!(s.effective_page_cache_bytes(), 32 * MIB);
        assert_eq!(s.effective_raw_cache_bytes(), 256 * MIB);
        assert_eq!(s.effective_cache_max_bytes(), 64 * MIB);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn env_suffixes_booleans_and_empty_values() {
        let lookup = lookup_from(vec![
            ("REMOVE1C_PAGE_CACHE_MB", "16MB"),
            ("REMOVE1C_RAW_CACHE_MB", "8m"),
            ("REMOVE1C_FORMS_CACHE", "YES"),
            ("REMOVE1C_CACHE_COMPRESSION", "off"),
            ("REMOVE1C_CACHE_DIR", "   "),
            ("REMOVE1C_STORAGE_MODE", ""),
        ]);
        let s = StorageSettings::from_source(&lookup, None).unwrap();
        assert_eq!(s.page_cache_mb, 16);
        assert_eq!(s.raw_cache_mb, 8);
        assert!(s.forms_cache);
        assert!(!s.cache_compression);
        // empty values are ignored -> defaults kept
        assert_eq!(s.cache_dir, default_cache_root());
        assert_eq!(s.mode, StorageMode::Auto);
    }

    #[test]
    fn invalid_env_values_error_clearly() {
        let lookup = lookup_from(vec![("REMOVE1C_STORAGE_MODE", "turbo")]);
        let err = StorageSettings::from_source(&lookup, None).unwrap_err();
        assert!(err.contains("REMOVE1C_STORAGE_MODE"), "err: {}", err);
        assert!(err.contains("turbo"));

        let lookup = lookup_from(vec![("REMOVE1C_PAGE_CACHE_MB", "abc")]);
        let err = StorageSettings::from_source(&lookup, None).unwrap_err();
        assert!(err.contains("REMOVE1C_PAGE_CACHE_MB"), "err: {}", err);

        let lookup = lookup_from(vec![("REMOVE1C_MEMORY_LIMIT_MB", "-5")]);
        assert!(StorageSettings::from_source(&lookup, None).is_err());

        let lookup = lookup_from(vec![("REMOVE1C_FORMS_CACHE", "maybe")]);
        let err = StorageSettings::from_source(&lookup, None).unwrap_err();
        assert!(err.contains("REMOVE1C_FORMS_CACHE"));
        assert!(err.contains("maybe"));

        let lookup = lookup_from(vec![
            ("REMOVE1C_MEMORY_LIMIT_MB", "1024"),
            ("REMOVE1C_MEMORY_HARD_LIMIT_MB", "512"),
        ]);
        let err = StorageSettings::from_source(&lookup, None).unwrap_err();
        assert!(err.contains("must be >="), "err: {}", err);
    }

    #[test]
    fn lenient_parse_warns_and_keeps_previous() {
        let (s, warnings) = {
            // from_env_with_fallback reads real env; emulate via a scoped
            // validation path using from_source + manual fallback semantics.
            let lookup = lookup_from(vec![
                ("REMOVE1C_STORAGE_MODE", "disk"),
                ("REMOVE1C_PAGE_CACHE_MB", "oops"),
                ("REMOVE1C_MEMORY_LIMIT_MB", "256"),
                ("REMOVE1C_MEMORY_HARD_LIMIT_MB", "128"),
            ]);
            let mut s = StorageSettings::default();
            let mut warnings = Vec::new();
            for key in ENV_KEYS {
                if let Some(v) = lookup(key) {
                    if let Err(e) = s.apply_key(key, &v, key) {
                        warnings.push(e);
                    }
                }
            }
            if let Err(e) = s.validate() {
                warnings.push(e);
                s.memory_hard_limit_mb = 0;
            }
            (s, warnings)
        };
        assert_eq!(s.mode, StorageMode::Disk);
        assert_eq!(s.page_cache_mb, DEFAULT_PAGE_CACHE_MB);
        assert_eq!(s.memory_limit_mb, 256);
        assert_eq!(s.memory_hard_limit_mb, 0);
        assert_eq!(warnings.len(), 2);
        assert!(warnings.iter().any(|w| w.contains("REMOVE1C_PAGE_CACHE_MB")));
        assert!(warnings.iter().any(|w| w.contains("HARD_LIMIT")));
    }

    #[test]
    fn from_env_with_fallback_never_fails() {
        let (s, _warnings) = StorageSettings::from_env_with_fallback();
        assert!(s.validate().is_ok());
        assert!(!s.cache_dir.as_os_str().is_empty());
        // Must agree with strict parser when the environment is valid.
        if let Ok(strict) = StorageSettings::from_env() {
            assert_eq!(s, strict);
        }
    }

    #[test]
    fn ini_parsing_and_round_trip() {
        let ini = "\u{feff}; comment\n[storage]\nmode = disk\npage_cache_mb = 12\nraw_cache_mb = 34MB\ncache_dir = \"C:\\cache dir\"\nforms_cache = no\ncache_compression = on\n\n[memory]\nlimit_mb = 100\nhard_limit_mb = 200\n[unknown]\nfoo = bar\n";
        let s = StorageSettings::from_ini_str(ini).unwrap();
        assert_eq!(s.mode, StorageMode::Disk);
        assert_eq!(s.page_cache_mb, 12);
        assert_eq!(s.raw_cache_mb, 34);
        assert_eq!(s.cache_dir, PathBuf::from(r"C:\cache dir"));
        assert!(!s.forms_cache);
        assert!(s.cache_compression);
        assert_eq!(s.memory_limit_mb, 100);
        assert_eq!(s.memory_hard_limit_mb, 200);

        let rendered = s.to_ini_string();
        let reparsed = StorageSettings::from_ini_str(&rendered).unwrap();
        assert_eq!(reparsed, s);
    }

    #[test]
    fn ini_errors_and_precedence_env_over_ini() {
        let err = StorageSettings::from_ini_str("[storage]\nmode = fast\n").unwrap_err();
        assert!(err.contains("INI line 2") && err.contains("fast"), "err: {}", err);
        let err = StorageSettings::from_ini_str("[storage]\npage_cache_mb = x\n").unwrap_err();
        assert!(err.contains("INI line 2") && err.contains("page_cache_mb"));

        let ini = "[storage]\nmode = hybrid\npage_cache_mb = 10\nraw_cache_mb = 20\n[memory]\nlimit_mb = 100\nhard_limit_mb = 200\n";
        let lookup = lookup_from(vec![
            ("REMOVE1C_STORAGE_MODE", "disk"),
            ("REMOVE1C_PAGE_CACHE_MB", "99"),
        ]);
        let s = StorageSettings::from_source(&lookup, Some(ini)).unwrap();
        assert_eq!(s.mode, StorageMode::Disk, "env overrides ini mode");
        assert_eq!(s.page_cache_mb, 99, "env overrides ini page cache");
        assert_eq!(s.raw_cache_mb, 20, "ini value kept");
        assert_eq!(s.memory_limit_mb, 100);
        assert_eq!(s.memory_hard_limit_mb, 200);
    }

    #[test]
    fn cache_dir_for_uses_base_hash() {
        let dir = temp_dir("cache");
        let base = dir.join("Base.1CD");
        std::fs::write(&base, b"x").unwrap();
        let s = StorageSettings::with_cache_dir(dir.join("root"));
        let cache = s.cache_dir_for(&base);
        let expected_hash = crate::startup::base_hash(&base);
        assert_eq!(expected_hash.len(), 16);
        assert_eq!(cache, dir.join("root").join(&expected_hash));
        // deterministic and does not create directories
        assert_eq!(s.cache_dir_for(&base), cache);
        assert!(!cache.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn memory_pressure_and_enforcement() {
        let mut s = StorageSettings::default();
        assert_eq!(s.pressure(50 * MIB), MemoryPressure::Ok);
        assert!(s.check_memory(u64::MAX).is_ok());

        s.memory_limit_mb = 100;
        s.memory_hard_limit_mb = 200;
        assert_eq!(s.pressure(99 * MIB), MemoryPressure::Ok);
        assert_eq!(s.pressure(100 * MIB), MemoryPressure::SoftLimit);
        assert_eq!(s.pressure(199 * MIB), MemoryPressure::SoftLimit);
        assert_eq!(s.pressure(200 * MIB), MemoryPressure::HardLimit);
        assert!(s.check_memory(150 * MIB).is_ok());
        let err = s.check_memory(250 * MIB).unwrap_err();
        assert!(err.contains("250.0"), "err: {}", err);
        assert!(err.contains("200"), "err: {}", err);
        assert!(err.contains("REMOVE1C_MEMORY_HARD_LIMIT_MB"));

        let st = s.memory_status_for(150 * MIB, 220 * MIB);
        assert_eq!(st.current_rss_bytes, 150 * MIB);
        assert_eq!(st.peak_rss_bytes, 220 * MIB);
        assert_eq!(st.soft_limit_bytes, 100 * MIB);
        assert_eq!(st.hard_limit_bytes, 200 * MIB);
        assert_eq!(st.pressure, MemoryPressure::SoftLimit);
        assert_eq!(st.page_cache_bytes, 64 * MIB);
        assert_eq!(st.raw_cache_bytes, 128 * MIB);
        let text = st.summary();
        assert!(text.contains("pressure=SoftLimit"));
        assert!(text.contains("soft_limit=100MB"));

        // hard-only limit
        let hard_only = StorageSettings {
            memory_limit_mb: 0,
            memory_hard_limit_mb: 64,
            ..StorageSettings::default()
        };
        assert_eq!(hard_only.pressure(10 * MIB), MemoryPressure::Ok);
        assert_eq!(hard_only.pressure(64 * MIB), MemoryPressure::HardLimit);
        assert_eq!(hard_only.resolved_mode(), StorageMode::Hybrid);
        assert!(hard_only.enforce_memory_limit().is_ok()
            || super::super::mem::current_rss_bytes() >= 64 * MIB);
    }

    #[test]
    fn global_settings_accessor_round_trips() {
        let _guard = GLOBAL_SETTINGS_TEST_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let previous = storage_settings();
        let custom = StorageSettings {
            mode: StorageMode::Hybrid,
            memory_limit_mb: 800,
            memory_hard_limit_mb: 1600,
            page_cache_mb: 16,
            raw_cache_mb: 48,
            cache_dir: PathBuf::from(r"C:\custom\cache"),
            forms_cache: false,
            cache_compression: false,
            cache_max_mb: 48,
        };
        set_storage_settings(custom.clone());
        assert_eq!(storage_settings(), custom);
        assert_eq!(effective_page_cache_bytes(), 16 * MIB);
        assert_eq!(effective_raw_cache_bytes(), 48 * MIB);
        assert_eq!(custom.effective_cache_max_bytes(), 48 * MIB);
        assert_eq!(effective_storage_mode(), StorageMode::Hybrid);
        assert_eq!(
            cache_dir_for(Path::new(r"C:\bases\demo")),
            Path::new(r"C:\custom\cache").join(crate::startup::base_hash(Path::new(r"C:\bases\demo")))
        );
        update_storage_settings(|s| s.mode = StorageMode::Disk);
        assert_eq!(with_storage_settings(|s| s.mode), StorageMode::Disk);
        let status = memory_status();
        assert_eq!(status.hard_limit_bytes, 1600 * MIB);
        let enforced = check_memory_limit();
        if status.current_rss_bytes >= 1600 * MIB {
            assert!(enforced.is_err());
        } else {
            assert!(enforced.is_ok());
        }
        set_storage_settings(previous);
    }

    #[test]
    fn ini_file_loader() {
        let dir = temp_dir("inifile");
        let path = dir.join("storage.ini");
        std::fs::write(&path, "[storage]\nmode = memory\npage_cache_mb = 7\n").unwrap();
        let s = StorageSettings::from_ini_file(&path).unwrap();
        assert_eq!(s.mode, StorageMode::Memory);
        assert_eq!(s.page_cache_mb, 7);
        assert!(StorageSettings::from_ini_file(&dir.join("missing.ini")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn summary_mentions_all_fields() {
        let mut s = StorageSettings::default();
        s.mode = StorageMode::Auto;
        s.memory_limit_mb = 300;
        let text = s.summary();
        assert!(text.contains("mode=auto"));
        assert!(text.contains("effective=hybrid"));
        assert!(text.contains("memory_limit_mb=300"));
        assert!(text.contains("page_cache_mb=64"));
        assert!(text.contains("raw_cache_mb=128"));
    }

    #[test]
    fn ini_path_resolution_prefers_explicit_config() {
        let default = PathBuf::from(r"C:\Users\me\AppData\Roaming\remove-1c\storage.ini");
        assert_eq!(
            resolve_ini_path(Some(r"C:\custom\settings.ini"), Some(default.clone())).unwrap(),
            PathBuf::from(r"C:\custom\settings.ini")
        );
        assert_eq!(
            resolve_ini_path(Some("  "), Some(default.clone())).unwrap(),
            default
        );
        assert_eq!(resolve_ini_path(None, Some(default.clone())).unwrap(), default);
        let err = resolve_ini_path(None, None).unwrap_err();
        assert!(err.contains("REMOVE1C_CONFIG"), "err: {}", err);
    }

    #[test]
    fn save_ini_file_is_atomic_and_round_trips() {
        let dir = temp_dir("saveini");
        let path = dir.join("nested").join("storage.ini");
        let mut s = StorageSettings {
            mode: StorageMode::Hybrid,
            memory_limit_mb: 256,
            memory_hard_limit_mb: 512,
            page_cache_mb: 12,
            raw_cache_mb: 48,
            cache_dir: dir.join("cache root"),
            forms_cache: false,
            cache_compression: true,
            cache_max_mb: 64,
        };
        save_ini_file(&s, &path).unwrap();
        assert_eq!(StorageSettings::from_ini_file(&path).unwrap(), s);

        // Overwriting an existing file replaces it completely.
        s.mode = StorageMode::Disk;
        s.page_cache_mb = 0;
        save_ini_file(&s, &path).unwrap();
        assert_eq!(StorageSettings::from_ini_file(&path).unwrap(), s);

        // No temporary files are left next to the target.
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftovers: {:?}", leftovers);

        // Invalid settings are rejected before writing.
        let bad = StorageSettings {
            cache_dir: PathBuf::new(),
            ..StorageSettings::default()
        };
        let bad_path = dir.join("bad.ini");
        assert!(save_ini_file(&bad, &bad_path).is_err());
        assert!(!bad_path.exists());

        // Config path helper honours REMOVE1C_CONFIG format rules.
        assert!(ini_path().is_ok(), "test host should resolve an INI path");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
