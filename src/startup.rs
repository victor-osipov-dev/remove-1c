//! 1C-style startup launcher: infobase list (`ibases.v8i`), import from the real
//! 1C launcher, path resolution and per-base working directories.
//!
//! The real launcher stores its list in `%APPDATA%\1C\1CEStart\ibases.v8i`
//! (a leftover `1CEStartt\ibases.v8i` also exists). The format is INI-like:
//!
//! ```text
//! [Name]
//! Connect=File="C:\path\to\base";
//! ID=6dd4aed1-a236-47d4-b202-742a4f16a3ca
//! OrderInList=32768
//! Folder=/
//! External=0
//! ClientConnectionSpeed=Normal
//! App=Auto
//! WA=1
//! Version=8.3
//! ```
//!
//! Our own store lives at `%APPDATA%\remove-1c\ibases.v8i` and is seeded from
//! the real launcher's lists on first run.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// One infobase entry from the launcher list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InfoBase {
    pub name: String,
    /// Raw `Connect` value, e.g. `File="C:\...";`.
    pub connect: String,
    pub id: String,
    /// Kept as a string to preserve the original format (may be fractional).
    pub order_in_list: String,
    pub folder: String,
    pub external: bool,
    /// `ClientConnectionSpeed=Low`.
    pub low_speed: bool,
    pub app: String,
    pub wa: bool,
    pub version: String,
}

impl Default for InfoBase {
    fn default() -> Self {
        InfoBase {
            name: String::new(),
            connect: String::new(),
            id: String::new(),
            order_in_list: String::new(),
            folder: "/".to_string(),
            external: false,
            low_speed: false,
            app: "Auto".to_string(),
            wa: true,
            version: "8.3".to_string(),
        }
    }
}

impl InfoBase {
    /// New file infobase with defaults (`External=0`, `ClientConnectionSpeed=Normal`,
    /// `App=Auto`, `WA=1`, `Version=8.3`, `Folder=/`).
    pub fn new_file(name: &str, path: &Path) -> InfoBase {
        let mut base = InfoBase::default();
        base.name = name.to_string();
        base.id = generate_id(name);
        base.set_connect_path(path);
        base
    }

    /// Parse `File="...";` from `connect` (also tolerates `File=<path>;` or an
    /// unquoted value). Percent escapes are not needed.
    pub fn connect_path(&self) -> Option<PathBuf> {
        parse_file_connect(&self.connect)
    }

    /// Set `connect` to `File="<path>";` with Windows-style path as given.
    pub fn set_connect_path(&mut self, path: &Path) {
        self.connect = format!("File=\"{}\";", path.display());
    }

    /// Human line shown under the list, e.g. `File="C:\Users\victor\Documents\InfoBase15";`.
    pub fn connect_display(&self) -> String {
        self.connect.trim().to_string()
    }
}

/// A parsed/generated `ibases.v8i` list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InfoBaseList {
    pub bases: Vec<InfoBase>,
}

impl InfoBaseList {
    /// Parse v8i text. Tolerant: skips blank lines and unknown keys, accepts
    /// `\r\n` or `\n`, and strips a leading BOM character if present.
    pub fn parse(text: &str) -> InfoBaseList {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut list = InfoBaseList::default();
        let mut current: Option<InfoBase> = None;

        for raw_line in text.lines() {
            let line = raw_line.trim_end_matches('\r').trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') && line.len() >= 2 {
                if let Some(base) = current.take() {
                    list.bases.push(base);
                }
                let name = line[1..line.len() - 1].trim().to_string();
                let mut base = InfoBase::default();
                base.name = name;
                current = Some(base);
                continue;
            }
            let Some(base) = current.as_mut() else {
                continue;
            };
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let value = value.trim();
            match key.to_ascii_lowercase().as_str() {
                "connect" => base.connect = value.to_string(),
                "id" => base.id = value.to_string(),
                "orderinlist" => base.order_in_list = value.to_string(),
                "folder" => base.folder = value.to_string(),
                "external" => base.external = parse_bool(value),
                "clientconnectionspeed" => base.low_speed = value.eq_ignore_ascii_case("low"),
                "app" => base.app = value.to_string(),
                "wa" => base.wa = parse_bool(value),
                "version" => base.version = value.to_string(),
                // Unknown keys are ignored (e.g. OrderInTree, which we do not store).
                _ => {}
            }
        }
        if let Some(base) = current.take() {
            list.bases.push(base);
        }
        list
    }

    /// Serialize to v8i format: CRLF line endings, trailing newline.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for base in &self.bases {
            out.push('[');
            out.push_str(&base.name);
            out.push_str("]\r\n");
            let lines = [
                ("Connect", base.connect.as_str()),
                ("ID", base.id.as_str()),
                ("OrderInList", base.order_in_list.as_str()),
                ("Folder", base.folder.as_str()),
                ("External", if base.external { "1" } else { "0" }),
                (
                    "ClientConnectionSpeed",
                    if base.low_speed { "Low" } else { "Normal" },
                ),
                ("App", base.app.as_str()),
                ("WA", if base.wa { "1" } else { "0" }),
                ("Version", base.version.as_str()),
            ];
            for (key, value) in lines {
                out.push_str(key);
                out.push('=');
                out.push_str(value);
                out.push_str("\r\n");
            }
        }
        out
    }

    /// Load a list from disk. Missing or unreadable files yield an empty list.
    /// Handles UTF-8 (with or without BOM), UTF-16LE/BE with BOM.
    pub fn load(path: &Path) -> InfoBaseList {
        match std::fs::read(path) {
            Ok(bytes) => InfoBaseList::parse(&decode_v8i_bytes(&bytes)),
            Err(_) => InfoBaseList::default(),
        }
    }

    /// Save to disk (creates parent directories), UTF-8 without BOM.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        std::fs::write(path, self.to_text().as_bytes())
    }

    /// Alphabetical by name (case-insensitive, Unicode/Cyrillic-aware), stable.
    pub fn sorted(&self) -> Vec<InfoBase> {
        let mut out = self.bases.clone();
        out.sort_by_key(|base| base.name.to_lowercase());
        out
    }

    /// Validate (non-empty unique name, non-empty valid-looking file path) and append.
    pub fn add(&mut self, name: &str, path: &Path) -> Result<(), String> {
        let name = validate_name(name)?;
        validate_path(path)?;
        if self.find_index(&name).is_some() {
            return Err(format!("База с именем «{}» уже существует", name));
        }
        let mut base = InfoBase::new_file(&name, path);
        base.order_in_list = self.next_order_in_list();
        self.bases.push(base);
        Ok(())
    }

    /// Validate and replace name/path of the entry at `index` (index into
    /// `self.bases`, not the sorted view). ID, order and other fields are kept.
    pub fn update(&mut self, index: usize, name: &str, path: &Path) -> Result<(), String> {
        let name = validate_name(name)?;
        validate_path(path)?;
        if index >= self.bases.len() {
            return Err(format!("Недопустимый индекс базы: {}", index));
        }
        let key = name_key(&name);
        if self
            .bases
            .iter()
            .enumerate()
            .any(|(i, b)| i != index && name_key(&b.name) == key)
        {
            return Err(format!("База с именем «{}» уже существует", name));
        }
        let base = &mut self.bases[index];
        base.name = name;
        base.set_connect_path(path);
        Ok(())
    }

    /// Remove the entry at `index`, returning it.
    pub fn remove(&mut self, index: usize) -> Option<InfoBase> {
        if index < self.bases.len() {
            Some(self.bases.remove(index))
        } else {
            None
        }
    }

    /// Find an entry by name (case-insensitive, trimmed).
    pub fn find_index(&self, name: &str) -> Option<usize> {
        let key = name_key(name);
        self.bases.iter().position(|b| name_key(&b.name) == key)
    }

    /// Load the application's own list if its file exists; otherwise import from
    /// the real 1C launcher configs (`1CEStart\ibases.v8i` and
    /// `1CEStartt\ibases.v8i`, merged, duplicates by name kept once) and save the
    /// imported list to the app store. Returns the list.
    pub fn load_or_import() -> InfoBaseList {
        if let Some(store) = default_store_path() {
            if store.is_file() {
                return InfoBaseList::load(&store);
            }
            let list = InfoBaseList {
                bases: import_1c_lists(),
            };
            let _ = list.save(&store);
            return list;
        }
        InfoBaseList {
            bases: import_1c_lists(),
        }
    }

    fn next_order_in_list(&self) -> String {
        let max = self
            .bases
            .iter()
            .filter_map(|b| b.order_in_list.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .fold(0.0_f64, f64::max);
        let next = if max <= 0.0 { 16384.0 } else { max + 16384.0 };
        if (next - next.round()).abs() < 1e-9 {
            format!("{}", next.round() as i64)
        } else {
            format!("{}", next)
        }
    }
}

/// App store: `%APPDATA%\remove-1c\ibases.v8i` (override root with env
/// `REMOVE1C_HOME`; fallback `HOME`). `None` if no location is known.
pub fn default_store_path() -> Option<PathBuf> {
    if let Some(home) = env_nonempty("REMOVE1C_HOME") {
        return Some(PathBuf::from(home).join("ibases.v8i"));
    }
    if let Some(appdata) = env_nonempty("APPDATA") {
        return Some(
            PathBuf::from(appdata)
                .join("remove-1c")
                .join("ibases.v8i"),
        );
    }
    if let Some(home) = env_nonempty("HOME") {
        return Some(
            PathBuf::from(home)
                .join(".config")
                .join("remove-1c")
                .join("ibases.v8i"),
        );
    }
    None
}

/// Read `%APPDATA%\1C\1CEStart\ibases.v8i` and `...\1CEStartt\ibases.v8i`,
/// merge by name (first wins), and return the entries.
pub fn import_1c_lists() -> Vec<InfoBase> {
    let Some(root) = onec_config_root() else {
        return Vec::new();
    };
    let files = [
        root.join("1CEStart").join("ibases.v8i"),
        root.join("1CEStartt").join("ibases.v8i"),
    ];
    let mut out: Vec<InfoBase> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for file in files {
        if !file.is_file() {
            continue;
        }
        let list = InfoBaseList::load(&file);
        for base in list.bases {
            if base.name.trim().is_empty() {
                continue;
            }
            if seen.insert(name_key(&base.name)) {
                out.push(base);
            }
        }
    }
    out
}

/// Resolve a launcher path to the concrete readable source:
/// - existing directory -> `dir/1Cv8.1CD` if it exists, else an error,
/// - existing file (`.1CD`, `.dt`, anything) -> itself,
/// - otherwise `Err("файл не найден ...")`.
pub fn resolve_base_source(path: &Path) -> Result<PathBuf, String> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_dir() => {
            let candidate = path.join("1Cv8.1CD");
            if candidate.is_file() {
                Ok(candidate)
            } else {
                Err(format!(
                    "В каталоге нет файла базы данных 1Cv8.1CD (1Cv8.1CD not found in directory): {}",
                    path.display()
                ))
            }
        }
        Ok(meta) if meta.is_file() => Ok(path.to_path_buf()),
        Ok(_) => Err(format!(
            "Путь не является файлом или каталогом (not a file or directory): {}",
            path.display()
        )),
        Err(_) => Err(format!(
            "файл не найден (file not found): {}",
            path.display()
        )),
    }
}

/// True if `path` looks like a `.dt` file (case-insensitive extension).
pub fn is_dt_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("dt"))
        .unwrap_or(false)
}

/// True if `path` looks like a 1C configuration file `.cf`
/// (case-insensitive extension).
pub fn is_cf_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("cf"))
        .unwrap_or(false)
}

/// Stable short hash (16 lowercase hex chars, FNV-1a 64) of the
/// canonicalized/lowercased path string.
pub fn base_hash(path: &Path) -> String {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut s = resolved.to_string_lossy().to_lowercase();
    while s.len() > 1
        && (s.ends_with('\\') || s.ends_with('/'))
        && !s.ends_with(":\\")
        && !s.ends_with(":/")
    {
        s.pop();
    }
    format!("{:016x}", fnv1a_64(s.as_bytes()))
}

/// Per-base working directory for app-owned project + data snapshot:
/// root = env `REMOVE1C_WORK` if set, else `%LOCALAPPDATA%\remove-1c\work`
/// (fallback `HOME/.local/share/remove-1c/work`), then `root/<base_hash>/`.
/// Creates nothing; the caller creates directories.
pub fn work_dir_for(path: &Path) -> PathBuf {
    let root = if let Some(dir) = env_nonempty("REMOVE1C_WORK") {
        PathBuf::from(dir)
    } else if let Some(local) = env_nonempty("LOCALAPPDATA") {
        PathBuf::from(local).join("remove-1c").join("work")
    } else if let Some(home) = env_nonempty("HOME") {
        PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("remove-1c")
            .join("work")
    } else {
        std::env::temp_dir().join("remove-1c").join("work")
    };
    root.join(base_hash(path))
}

/// Load storage/memory settings (optional INI file + environment) into the
/// process-global settings and return them. Invalid values fall back to
/// defaults and are reported on stderr. Call once at process startup; lazy
/// [`crate::core::storage::storage_settings`] also initializes on first use.
pub fn init_storage_settings() -> crate::core::storage::StorageSettings {
    let (settings, warnings) = crate::core::storage::StorageSettings::from_env_with_fallback();
    for warning in warnings {
        eprintln!("remove-1c: storage settings: {}", warning);
    }
    crate::core::storage::set_storage_settings(settings.clone());
    settings
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn onec_config_root() -> Option<PathBuf> {
    if let Some(appdata) = env_nonempty("APPDATA") {
        return Some(PathBuf::from(appdata).join("1C"));
    }
    if let Some(profile) = env_nonempty("USERPROFILE") {
        return Some(
            PathBuf::from(profile)
                .join("AppData")
                .join("Roaming")
                .join("1C"),
        );
    }
    None
}

fn parse_bool(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn name_key(name: &str) -> String {
    name.trim().to_lowercase()
}

fn validate_name(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Имя информационной базы не может быть пустым (name is empty)".to_string());
    }
    if trimmed.contains('\r') || trimmed.contains('\n') {
        return Err("Имя информационной базы содержит недопустимые символы".to_string());
    }
    Ok(trimmed.to_string())
}

fn validate_path(path: &Path) -> Result<String, String> {
    let s = path.to_string_lossy();
    if s.trim().is_empty() {
        return Err("Путь к информационной базе не может быть пустым (path is empty)".to_string());
    }
    if s.contains('"') || s.contains('\r') || s.contains('\n') || s.contains('\0') {
        return Err(format!(
            "Недопустимый путь к информационной базе (invalid path): {}",
            s
        ));
    }
    Ok(s.into_owned())
}

/// Extract the path from a `Connect` value (`File="...";`, `File=...;`, unquoted).
fn parse_file_connect(connect: &str) -> Option<PathBuf> {
    let trimmed = connect.trim();
    if trimmed.is_empty() {
        return None;
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() < 5 || !bytes[..4].eq_ignore_ascii_case(b"file") {
        return None;
    }
    let mut i = 4;
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'=' {
        return None;
    }
    i += 1;
    let rest = trimmed[i..].trim_start();
    let raw = if let Some(after) = rest.strip_prefix('"') {
        let end = after.find('"')?;
        &after[..end]
    } else if let Some(after) = rest.strip_prefix('\'') {
        let end = after.find('\'')?;
        &after[..end]
    } else {
        let end = rest.find(';').unwrap_or(rest.len());
        rest[..end].trim()
    };
    if raw.trim().is_empty() {
        None
    } else {
        Some(PathBuf::from(raw))
    }
}

/// Decode raw `ibases.v8i` bytes: UTF-16LE/BE with BOM, or UTF-8 (with/without BOM).
pub fn decode_v8i_bytes(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    let s = String::from_utf8_lossy(bytes);
    s.strip_prefix('\u{feff}').unwrap_or(&s).to_string()
}

fn fnv1a_64(data: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Generate a UUID-v4-looking ID without external crates, seeded from time,
/// process id and name hash. Formatted `8-4-4-4-12` lowercase hex.
fn generate_id(name: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id() as u64;
    let name_hash = fnv1a_64(name.to_lowercase().as_bytes());

    let mut state = (nanos as u64)
        ^ ((nanos >> 64) as u64).rotate_left(29)
        ^ pid.wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ name_hash.rotate_left(17);

    let mut bytes = [0u8; 16];
    for chunk in bytes.chunks_exact_mut(8) {
        state = splitmix64(state);
        chunk.copy_from_slice(&state.to_le_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40; // version 4
    bytes[8] = (bytes[8] & 0x3f) | 0x80; // RFC 4122 variant

    let hex: String = bytes.iter().map(|b| format!("{:02x}", b)).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "[Бухгалтерия предприятия учебная]\n\
Connect=File=\"C:\\Users\\victor\\Documents\\1C/AccountingEduc\";\n\
ID=6dd4aed1-a236-47d4-b202-742a4f16a3ca\n\
OrderInList=32768\n\
Folder=/\n\
OrderInTree=16640\n\
External=0\n\
ClientConnectionSpeed=Normal\n\
App=Auto\n\
WA=1\n\
Version=8.3\n";

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "remove1c-startup-test-{}-{}-{}",
            tag,
            std::process::id(),
            nanos
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn cleanup(dir: &Path) {
        let _ = std::fs::remove_dir_all(dir);
    }

    fn looks_like_uuid_v4(s: &str) -> bool {
        if s.len() != 36 {
            return false;
        }
        let groups: Vec<&str> = s.split('-').collect();
        if groups.iter().map(|g| g.len()).collect::<Vec<_>>() != vec![8, 4, 4, 4, 12] {
            return false;
        }
        if !s.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
            return false;
        }
        groups[2].starts_with('4') && matches!(groups[3].chars().next(), Some('8' | '9' | 'a' | 'b'))
    }

    #[test]
    fn parses_exact_sample_and_round_trips() {
        let list = InfoBaseList::parse(SAMPLE);
        assert_eq!(list.bases.len(), 1);
        let base = &list.bases[0];
        assert_eq!(base.name, "Бухгалтерия предприятия учебная");
        assert_eq!(
            base.connect,
            "File=\"C:\\Users\\victor\\Documents\\1C/AccountingEduc\";"
        );
        assert_eq!(
            base.connect_path().unwrap().to_string_lossy(),
            "C:\\Users\\victor\\Documents\\1C/AccountingEduc"
        );
        assert_eq!(base.id, "6dd4aed1-a236-47d4-b202-742a4f16a3ca");
        assert_eq!(base.order_in_list, "32768");
        assert_eq!(base.folder, "/");
        assert!(!base.external);
        assert!(!base.low_speed);
        assert_eq!(base.app, "Auto");
        assert!(base.wa);
        assert_eq!(base.version, "8.3");
        assert_eq!(base.connect_display(), base.connect);
        assert_eq!(
            base.connect_display(),
            "File=\"C:\\Users\\victor\\Documents\\1C/AccountingEduc\";"
        );

        let text = list.to_text();
        assert!(text.contains("]\r\n"));
        assert!(text.ends_with("\r\n"));
        let reparsed = InfoBaseList::parse(&text);
        assert_eq!(reparsed, list);
    }

    #[test]
    fn parses_low_speed_and_connect_variants() {
        let text = "[Slow]\r\n\
Connect=File=\"D:\\Базы\\Моя база\";\r\n\
ID=aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee\r\n\
OrderInList=16384.5\r\n\
Folder=/\r\n\
External=1\r\n\
ClientConnectionSpeed=Low\r\n\
App=Auto\r\n\
WA=0\r\n\
Version=8.3\r\n\r\n\
[Unquoted]\n\
Connect=File=C:\\Bases\\Plain;\n\
WA=1\n";
        let list = InfoBaseList::parse(text);
        assert_eq!(list.bases.len(), 2);
        let slow = &list.bases[0];
        assert_eq!(slow.name, "Slow");
        assert!(slow.low_speed);
        assert!(slow.external);
        assert!(!slow.wa);
        assert_eq!(slow.order_in_list, "16384.5");
        assert_eq!(
            slow.connect_path().unwrap().to_string_lossy(),
            "D:\\Базы\\Моя база"
        );

        let plain = &list.bases[1];
        assert_eq!(plain.name, "Unquoted");
        assert_eq!(
            plain.connect_path().unwrap().to_string_lossy(),
            "C:\\Bases\\Plain"
        );
        assert!(!plain.low_speed);
        assert!(plain.wa);

        // connect path parser variants
        let mut b = InfoBase::default();
        b.connect = "File=\"C:\\A B\\C\";".to_string();
        assert_eq!(b.connect_path(), Some(PathBuf::from("C:\\A B\\C")));
        b.connect = "file=\"C:\\x\";".to_string();
        assert_eq!(b.connect_path(), Some(PathBuf::from("C:\\x")));
        b.connect = "File = \"C:\\y\";".to_string();
        assert_eq!(b.connect_path(), Some(PathBuf::from("C:\\y")));
        b.connect = "WS=http://example/".to_string();
        assert_eq!(b.connect_path(), None);
        b.connect = "".to_string();
        assert_eq!(b.connect_path(), None);
    }

    #[test]
    fn decodes_bom_crlf_and_utf16le() {
        let dir = temp_dir("utf16");
        let sample = "[База]\r\nConnect=File=\"C:\\Data\\База\";\r\nID=1\r\nWA=1\r\n";

        // UTF-8 BOM + CRLF
        let utf8_path = dir.join("utf8.v8i");
        let mut utf8_bytes = vec![0xEF, 0xBB, 0xBF];
        utf8_bytes.extend_from_slice(sample.as_bytes());
        std::fs::write(&utf8_path, &utf8_bytes).unwrap();
        let l8 = InfoBaseList::load(&utf8_path);
        assert_eq!(l8.bases.len(), 1);
        assert_eq!(l8.bases[0].name, "База");
        assert_eq!(l8.bases[0].connect_path().unwrap(), PathBuf::from("C:\\Data\\База"));

        // explicit BOM char in parse input
        let prefixed = format!("\u{feff}{}", SAMPLE);
        assert_eq!(InfoBaseList::parse(&prefixed), InfoBaseList::parse(SAMPLE));

        // UTF-16LE with BOM
        let utf16_path = dir.join("utf16.v8i");
        let mut utf16_bytes = vec![0xFF, 0xFE];
        for unit in sample.encode_utf16() {
            utf16_bytes.extend_from_slice(&unit.to_le_bytes());
        }
        std::fs::write(&utf16_path, &utf16_bytes).unwrap();
        let l16 = InfoBaseList::load(&utf16_path);
        assert_eq!(l16.bases.len(), 1);
        assert_eq!(l16.bases[0].name, "База");
        assert_eq!(
            l16.bases[0].connect_path().unwrap(),
            PathBuf::from("C:\\Data\\База")
        );
        assert!(l16.bases[0].wa);

        // UTF-16BE with BOM via decoder
        let mut be = vec![0xFE, 0xFF];
        for unit in sample.encode_utf16() {
            be.extend_from_slice(&unit.to_be_bytes());
        }
        assert_eq!(decode_v8i_bytes(&be), sample);

        cleanup(&dir);
    }

    #[test]
    fn add_update_remove_validation() {
        let mut list = InfoBaseList::default();
        // empty/whitespace name
        assert!(list.add("", Path::new(r"C:\Base1")).is_err());
        assert!(list.add("   ", Path::new(r"C:\Base1")).is_err());
        // empty/whitespace path
        assert!(list.add("Base1", Path::new("")).is_err());
        assert!(list.add("Base1", Path::new("   ")).is_err());
        // invalid path with quote/newline
        assert!(list.add("Base1", Path::new("C:\\bad\"path")).is_err());

        // first add fills order 16384, generates UUID-v4 id, defaults
        list.add("Alpha", Path::new(r"C:\Bases\Alpha")).unwrap();
        {
            let b = &list.bases[0];
            assert_eq!(b.name, "Alpha");
            assert_eq!(b.connect, r#"File="C:\Bases\Alpha";"#);
            assert!(looks_like_uuid_v4(&b.id));
            assert_eq!(b.order_in_list, "16384");
            assert_eq!(b.folder, "/");
            assert!(!b.external);
            assert!(!b.low_speed);
            assert_eq!(b.app, "Auto");
            assert!(b.wa);
            assert_eq!(b.version, "8.3");
        }
        list.add("Бета", Path::new(r"C:\Bases\Бета")).unwrap();
        assert_eq!(list.bases[1].order_in_list, "32768");
        assert_eq!(list.to_text().matches("OrderInList=").count(), 2);

        // duplicate name (exact and case-insensitive)
        assert!(list.add("Alpha", Path::new(r"C:\Other")).is_err());
        assert!(list.add("alpha", Path::new(r"C:\Other")).is_err());
        assert!(list.add("  ALPHA  ", Path::new(r"C:\Other")).is_err());
        assert!(list.add("бета", Path::new(r"C:\Other")).is_err());

        // find_index case-insensitive
        assert_eq!(list.find_index("alpha"), Some(0));
        assert_eq!(list.find_index("  БЕТА "), Some(1));
        assert_eq!(list.find_index("missing"), None);

        // update keeps ID/order/other fields
        list.add("Gamma", Path::new(r"C:\Bases\Gamma")).unwrap();
        let old_id = list.bases[1].id.clone();
        let old_order = list.bases[1].order_in_list.clone();
        list.update(1, "Бета новая", Path::new(r"D:\new\Beta"))
            .unwrap();
        assert_eq!(list.bases[1].name, "Бета новая");
        assert_eq!(list.bases[1].connect, r#"File="D:\new\Beta";"#);
        assert_eq!(list.bases[1].id, old_id);
        assert_eq!(list.bases[1].order_in_list, old_order);

        // updating own name (case change) is allowed
        list.update(1, "БЕТА НОВАЯ", Path::new(r"D:\new\Beta"))
            .unwrap();
        assert_eq!(list.bases[1].name, "БЕТА НОВАЯ");

        // update validation: duplicate other index, empty name/path, bad index
        assert!(list.update(1, "alpha", Path::new(r"D:\x")).is_err());
        assert!(list.update(1, "Gamma", Path::new(r"D:\x")).is_err());
        assert!(list.update(1, "", Path::new(r"D:\x")).is_err());
        assert!(list.update(1, "Valid", Path::new("")).is_err());
        assert!(list.update(99, "Valid", Path::new(r"D:\x")).is_err());
        assert_eq!(list.bases.len(), 3);
        assert_eq!(list.bases[1].name, "БЕТА НОВАЯ");

        // add after parsed fractional orders picks next multiple-ish value
        let parsed = InfoBaseList::parse(
            "[DemoEx1]\nConnect=File=\"C:\\Demo\";\nOrderInList=16725.3333333333\n",
        );
        let mut list2 = parsed;
        list2.add("Next", Path::new(r"C:\Next")).unwrap();
        let next: f64 = list2.bases[1].order_in_list.parse().unwrap();
        assert!(next > 33109.0 && next < 33110.0, "next order = {}", next);

        // remove returns entry, out-of-range returns None
        let removed = list.remove(0).unwrap();
        assert_eq!(removed.name, "Alpha");
        assert_eq!(list.bases.len(), 2);
        assert!(list.remove(10).is_none());
        assert_eq!(list.bases.len(), 2);
    }

    #[test]
    fn sorted_is_cyrillic_aware_alphabetical_and_stable() {
        let mut list = InfoBaseList::default();
        for name in ["Яблоко", "арбуз", "Бананы", "ёлка", "Ель", "Alpha", "beta"] {
            list.add(name, Path::new(r"C:\Bases\x")).unwrap();
        }
        // Two entries whose lowercase names are equal -> stability check
        // (pushed directly because `add` rejects case-insensitive duplicates)
        list.bases
            .push(InfoBase::new_file("Дуб", Path::new(r"C:\Bases\1")));
        list.bases
            .push(InfoBase::new_file("дуб", Path::new(r"C:\Bases\2")));

        let sorted = list.sorted();
        let names: Vec<&str> = sorted.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "Alpha", "beta", "арбуз", "Бананы", "Дуб", "дуб", "Ель", "Яблоко", "ёлка"
            ]
        );
        // original list order untouched
        assert_eq!(list.bases[0].name, "Яблоко");
    }

    #[test]
    fn resolve_source_and_dt_detection() {
        let dir = temp_dir("resolve");
        let empty_dir = dir.join("empty");
        std::fs::create_dir_all(&empty_dir).unwrap();

        // dir without 1Cv8.1CD errors
        let err = resolve_base_source(&empty_dir).unwrap_err();
        assert!(err.contains("1Cv8.1CD"), "error was: {}", err);

        // dir with 1Cv8.1CD resolves
        let db_dir = dir.join("db");
        std::fs::create_dir_all(&db_dir).unwrap();
        let db_file = db_dir.join("1Cv8.1CD");
        std::fs::write(&db_file, b"x").unwrap();
        assert_eq!(resolve_base_source(&db_dir).unwrap(), db_file);
        assert_eq!(resolve_base_source(&db_file).unwrap(), db_file);

        // missing path errors
        let missing = dir.join("does-not-exist");
        let err = resolve_base_source(&missing).unwrap_err();
        assert!(err.contains("файл не найден"), "error was: {}", err);

        // .dt file resolves and is_dt_file true (case-insensitive)
        let dt_file = dir.join("backup.DT");
        std::fs::write(&dt_file, b"dt").unwrap();
        assert_eq!(resolve_base_source(&dt_file).unwrap(), dt_file);
        assert!(is_dt_file(&dt_file));
        assert!(is_dt_file(Path::new(r"C:\bases\my.dt")));
        assert!(!is_dt_file(&db_file));
        assert!(!is_dt_file(&db_dir));

        // .cf configuration file resolves and is_cf_file true (case-insensitive)
        let cf_file = dir.join("config.CF");
        std::fs::write(&cf_file, b"cf").unwrap();
        assert_eq!(resolve_base_source(&cf_file).unwrap(), cf_file);
        assert!(is_cf_file(&cf_file));
        assert!(is_cf_file(Path::new(r"C:\bases\my.cf")));
        assert!(!is_cf_file(&dt_file));
        assert!(!is_cf_file(&db_file));

        cleanup(&dir);
    }

    #[test]
    fn hash_and_work_dir_are_stable() {
        let dir = temp_dir("hash");
        let file = dir.join("Base.1CD");
        std::fs::write(&file, b"x").unwrap();

        let h1 = base_hash(&file);
        let h2 = base_hash(&file);
        assert_eq!(h1, h2);
        assert_eq!(h1.len(), 16);
        assert!(h1.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));

        // non-existing path hashing is case-insensitive and deterministic
        let n1 = base_hash(&dir.join("NoSuchDir").join("Base"));
        let n2 = base_hash(&dir.join("nosuchdir").join("base"));
        assert_eq!(n1, n2);
        assert_eq!(n1.len(), 16);

        let work = work_dir_for(&file);
        assert_eq!(work.file_name().unwrap().to_string_lossy(), h1);
        assert!(!work.exists(), "work_dir_for must not create directories");
        let work2 = work_dir_for(&file);
        assert_eq!(work, work2);
        assert!(work.starts_with(work.parent().unwrap()));

        cleanup(&dir);
    }

    #[test]
    fn save_and_load_round_trip_to_temp() {
        let dir = temp_dir("save");
        let store = dir.join("nested").join("deeper").join("ibases.v8i");

        // load of missing file is empty
        assert_eq!(InfoBaseList::load(&store), InfoBaseList::default());

        let mut list = InfoBaseList::parse(SAMPLE);
        list.add("Курс", Path::new(r"C:\Users\victor\Documents\1С\Курс"))
            .unwrap();
        list.bases[1].id = "4e84eab0-ad1c-4fcb-8f90-88199cfad42c".to_string();
        list.bases[1].order_in_list = "16384".to_string();
        list.save(&store).unwrap();
        assert!(store.is_file());

        let raw = std::fs::read(&store).unwrap();
        assert!(!raw.starts_with(&[0xEF, 0xBB, 0xBF]));
        let loaded = InfoBaseList::load(&store);
        assert_eq!(loaded, list);

        cleanup(&dir);
    }

    #[test]
    fn new_file_and_connect_helpers() {
        let mut base = InfoBase::new_file("Test Base", Path::new(r"C:\Users\victor\Documents\InfoBase15"));
        assert_eq!(base.name, "Test Base");
        assert_eq!(base.id.len(), 36);
        assert!(looks_like_uuid_v4(&base.id));
        assert_eq!(base.connect, "File=\"C:\\Users\\victor\\Documents\\InfoBase15\";");
        assert_eq!(base.connect_display(), "File=\"C:\\Users\\victor\\Documents\\InfoBase15\";");
        assert_eq!(
            base.connect_path(),
            Some(PathBuf::from(r"C:\Users\victor\Documents\InfoBase15"))
        );
        assert_eq!(base.folder, "/");
        assert!(!base.external);
        assert!(!base.low_speed);
        assert_eq!(base.app, "Auto");
        assert!(base.wa);
        assert_eq!(base.version, "8.3");
        assert_eq!(InfoBase::default().version, "8.3");
        assert_eq!(InfoBase::default().app, "Auto");

        base.set_connect_path(Path::new(r"D:\Bases\Новая база"));
        assert_eq!(base.connect, "File=\"D:\\Bases\\Новая база\";");
        assert_eq!(base.connect_display(), "File=\"D:\\Bases\\Новая база\";");
        assert_eq!(
            base.connect_path(),
            Some(PathBuf::from(r"D:\Bases\Новая база"))
        );
    }

    #[test]
    fn init_storage_settings_updates_global() {
        let previous = crate::core::storage::storage_settings();
        let loaded = init_storage_settings();
        assert_eq!(crate::core::storage::storage_settings(), loaded);
        assert!(loaded.validate().is_ok());
        crate::core::storage::set_storage_settings(previous);
    }

    #[test]
    fn default_store_path_respects_remove1c_home() {
        let old = std::env::var_os("REMOVE1C_HOME");
        let dir = temp_dir("home");
        std::env::set_var("REMOVE1C_HOME", &dir);
        let store = default_store_path();
        match old {
            Some(v) => std::env::set_var("REMOVE1C_HOME", v),
            None => std::env::remove_var("REMOVE1C_HOME"),
        }
        assert_eq!(store, Some(dir.join("ibases.v8i")));
        cleanup(&dir);
    }
}
