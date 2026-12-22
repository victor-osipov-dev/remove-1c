//! Roles, object rights and users (1C "Роли", "Права", "Пользователи").
//!
//! A [`Role`] grants [`Right`]s on metadata objects (and global rights such as
//! administration). A [`User`] gets rights through the roles assigned to it;
//! [`RightsManager`] stores roles and users and answers effective-rights
//! questions the way a session does:
//!
//! * rights of all roles are united;
//! * [`Right::Administration`] grants every right on every object;
//! * disabled and unknown users have no rights;
//! * names are matched case-insensitively (1C identifiers).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

use super::Configuration;
use crate::core::Value;

/// Well-known 1C right GUIDs from role rights files (`CONFIG/<role_guid>.0`).
///
/// Verified meanings:
/// * [`RIGHT_GUID_READ`] — «Чтение» on catalogs/documents/registers; the same
///   GUID is also the base «Просмотр»/«Использование» right of reports and
///   data processors, so it maps to [`Right::Read`] for every object kind.
/// * [`RIGHT_GUID_VIEW`] — «Просмотр» (view only, without data read). The model
///   has no separate `View` right, so it conservatively maps to [`Right::Read`].
/// * [`RIGHT_GUID_INSERT`] — «Добавление» → [`Right::Insert`].
/// * [`RIGHT_GUID_UPDATE`] — «Изменение» → [`Right::Update`].
///
/// Other right GUIDs are deliberately not mapped: the GUIDs for «Удаление»
/// (Delete), «Проведение» (Post), administration and other platform rights
/// (for example `fb88c756-…` for interactive deletion) have not been verified
/// against real role files, so role decoding ignores them instead of inventing
/// a meaning. They can still be granted explicitly through the model API.
pub const RIGHT_GUID_READ: &str = "aa6448f2-be0f-42ea-ba26-1af7f52b5b65";
pub const RIGHT_GUID_VIEW: &str = "b5f861d3-d9c5-45ec-98bf-0ed4d489a351";
pub const RIGHT_GUID_INSERT: &str = "33200740-82b0-4de7-8556-d3fb25ca4328";
pub const RIGHT_GUID_UPDATE: &str = "287b74b8-3a66-4a76-ba27-4f1f6a93770e";

/// Metadata class code of a role descriptor in `Configuration::metadata_refs`.
const ROLE_METADATA_KIND_CODE: i64 = 6;

/// Maps a 1C right GUID (case-insensitive) to a model [`Right`].
///
/// Returns `None` for GUIDs whose meaning has not been verified; see the
/// module-level note on [`RIGHT_GUID_READ`] for the known set.
pub fn right_from_guid(guid: &str) -> Option<Right> {
    let guid = guid.trim();
    if guid.eq_ignore_ascii_case(RIGHT_GUID_READ) || guid.eq_ignore_ascii_case(RIGHT_GUID_VIEW) {
        Some(Right::Read)
    } else if guid.eq_ignore_ascii_case(RIGHT_GUID_INSERT) {
        Some(Right::Insert)
    } else if guid.eq_ignore_ascii_case(RIGHT_GUID_UPDATE) {
        Some(Right::Update)
    } else {
        None
    }
}

/// Maps a model [`Right`] back to its 1C right GUID.
///
/// Only rights whose GUIDs have been verified are mapped (`Read`, `Insert`,
/// `Update`); `Delete`, `Post` and `Administration` return `None`.
pub fn right_to_guid(right: Right) -> Option<&'static str> {
    match right {
        Right::Read => Some(RIGHT_GUID_READ),
        Right::Insert => Some(RIGHT_GUID_INSERT),
        Right::Update => Some(RIGHT_GUID_UPDATE),
        Right::Delete | Right::Post | Right::Administration => None,
    }
}

/// Role names that mean full access to the infobase. Compared
/// case-insensitively and ignoring spaces/underscores/hyphens, so
/// «ПолныеПрава» and «Полные права» are the same role.
const ADMIN_ROLE_NAMES: [&str; 3] = [
    "полныеправа",
    "администраторсистемы",
    "администратор",
];

pub fn is_admin_role_name(name: &str) -> bool {
    let normalized: String = name
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '_' && *c != '-')
        .flat_map(|c| c.to_lowercase())
        .collect();
    ADMIN_ROLE_NAMES.contains(&normalized.as_str())
}

/// Object/global right.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Right {
    Read,
    Insert,
    Update,
    Delete,
    Post,
    /// Administrative right: grants every other right.
    Administration,
}

impl Right {
    pub fn all() -> [Right; 6] {
        [
            Right::Read,
            Right::Insert,
            Right::Update,
            Right::Delete,
            Right::Post,
            Right::Administration,
        ]
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Right::Read => "Read",
            Right::Insert => "Insert",
            Right::Update => "Update",
            Right::Delete => "Delete",
            Right::Post => "Post",
            Right::Administration => "Administration",
        }
    }

    /// Parses a right name case-insensitively: the canonical English names
    /// (`Read`, `Insert`, ...) and the Russian 1C aliases (`Чтение`,
    /// `Добавление`, ...).
    pub fn parse(name: &str) -> Option<Right> {
        let lower = name.trim().to_lowercase();
        match lower.as_str() {
            "read" | "чтение" => Some(Right::Read),
            "insert" | "добавление" => Some(Right::Insert),
            "update" | "изменение" => Some(Right::Update),
            "delete" | "удаление" => Some(Right::Delete),
            "post" | "проведение" => Some(Right::Post),
            "administration" | "администрирование" => Some(Right::Administration),
            _ => None,
        }
    }
}

impl fmt::Display for Right {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

// ---- Password hashing (PBKDF2-HMAC-SHA256, no external crates) -----------

/// Default PBKDF2 iteration count for new passwords. Stored per user so the
/// count can be raised later without invalidating existing hashes.
pub const DEFAULT_PASSWORD_ITERATIONS: u32 = 10_000;
const PASSWORD_SALT_BYTES: usize = 16;
const PASSWORD_HASH_BYTES: usize = 32;

/// SHA-256 (FIPS 180-4) over `data`.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7)
                ^ w[i - 15].rotate_right(18)
                ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17)
                ^ w[i - 2].rotate_right(19)
                ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        let hashed = sha256(key);
        block[..32].copy_from_slice(&hashed);
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Vec::with_capacity(64 + msg.len());
    let mut outer = Vec::with_capacity(64 + 32);
    for b in block {
        inner.push(b ^ 0x36);
        outer.push(b ^ 0x5c);
    }
    inner.extend_from_slice(msg);
    let inner_hash = sha256(&inner);
    outer.extend_from_slice(&inner_hash);
    sha256(&outer)
}

fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iterations: u32, out_len: usize) -> Vec<u8> {
    let iterations = iterations.max(1);
    let mut out = Vec::with_capacity(out_len);
    let mut block_index: u32 = 1;
    while out.len() < out_len {
        let mut salt_block = Vec::with_capacity(salt.len() + 4);
        salt_block.extend_from_slice(salt);
        salt_block.extend_from_slice(&block_index.to_be_bytes());
        let mut u = hmac_sha256(password, &salt_block);
        let mut t = u;
        for _ in 1..iterations {
            u = hmac_sha256(password, &u);
            for i in 0..32 {
                t[i] ^= u[i];
            }
        }
        out.extend_from_slice(&t);
        block_index = block_index.wrapping_add(1);
    }
    out.truncate(out_len);
    out
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{:02x}", byte));
    }
    out
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    if text.len() % 2 != 0 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let bytes = text.as_bytes();
    for i in (0..bytes.len()).step_by(2) {
        let hi = (bytes[i] as char).to_digit(16)? as u8;
        let lo = (bytes[i + 1] as char).to_digit(16)? as u8;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

/// Fresh random salt (16 bytes) derived from SHA-256 over time, a process-wide
/// counter and process identity. Good enough for unique per-user salts without
/// adding a dependency; not a cryptographic RNG.
fn generate_salt() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let stack_marker = 0u8;
    let seed = format!(
        "{}:{}:{:p}:{}",
        nanos,
        counter,
        &stack_marker as *const u8,
        std::process::id()
    );
    let digest = sha256(seed.as_bytes());
    hex_encode(&digest[..PASSWORD_SALT_BYTES])
}

/// Hashes a non-empty password into `(hash_hex, salt_hex, iterations)`.
/// Returns empty strings and zero iterations for an empty password.
pub fn hash_password(password: &str) -> (String, String, u32) {
    hash_password_with_iterations(password, DEFAULT_PASSWORD_ITERATIONS)
}

/// Same as [`hash_password`] with an explicit iteration count (for tests or
/// future cost upgrades).
pub fn hash_password_with_iterations(password: &str, iterations: u32) -> (String, String, u32) {
    if password.is_empty() {
        return (String::new(), String::new(), 0);
    }
    let iterations = iterations.max(1);
    let salt_hex = generate_salt();
    let salt = hex_decode(&salt_hex).expect("generated salt is valid hex");
    let hash = pbkdf2_hmac_sha256(
        password.as_bytes(),
        &salt,
        iterations,
        PASSWORD_HASH_BYTES,
    );
    (hex_encode(&hash), salt_hex, iterations)
}

/// Constant-time byte comparison.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Verifies `password` against the stored hash/salt/iterations. A user without
/// a stored password accepts any password (login without password as before).
pub fn verify_password(
    password: &str,
    password_hash: &str,
    password_salt: &str,
    password_iterations: u32,
) -> bool {
    if password_hash.is_empty() {
        return true;
    }
    let Some(salt) = hex_decode(password_salt) else {
        return false;
    };
    let Some(expected) = hex_decode(password_hash) else {
        return false;
    };
    let iterations = if password_iterations == 0 {
        DEFAULT_PASSWORD_ITERATIONS
    } else {
        password_iterations
    };
    let actual = pbkdf2_hmac_sha256(password.as_bytes(), &salt, iterations, expected.len());
    constant_time_eq(&actual, &expected)
}

// ---- Row-level security (RLS) expression language -------------------------

/// A row-level restriction attached to a role for one metadata object.
///
/// The expression is a small, safe predicate language (never BSL):
///
/// ```text
/// expr    := ['ГДЕ' | 'WHERE'] or
/// or      := and (('ИЛИ' | 'OR') and)*
/// and     := not (('И' | 'AND') not)*
/// not     := ('НЕ' | 'NOT') not | primary
/// primary := '(' ['ГДЕ' | 'WHERE'] expr ')' | predicate
/// predicate := operand op operand
///             | operand ('В' | 'IN') '(' operand (',' operand)* ')'
///             | operand ('НЕ В' | 'NOT IN') '(' operand (',' operand)* ')'
///             | operand ('ЕСТЬ' | 'IS') 'NULL'
///             | operand ('НЕ ЕСТЬ' | 'IS NOT') 'NULL'
///             | bool-literal | &parameter
/// op      := '=' | '<>' | '!=' | '<' | '<=' | '>' | '>='
/// operand := string literal ('...' or "...") | number | date literal |
///            Истина/True/Да | Ложь/False/Нет | NULL | field | &parameter
/// ```
///
/// Field names are matched case-insensitively against result/source columns
/// (dotted names fall back to their last component). `&Параметр` operands are
/// resolved from the session parameter map; a missing parameter makes the
/// predicate "unknown", which never allows a row (fail-closed). Unknown
/// fields, type-incompatible comparisons and NULL operands likewise never
/// allow a row. Expressions attached to the same object across a user's roles
/// are combined with OR (a row is visible when at least one restriction allows
/// it), as in 1C.
///
/// Expressions may also be 1C access-restriction template scripts
/// (`#Если ... #Тогда ... #Иначе ... #КонецЕсли`, `#Имя(аргументы)`). They are
/// expanded by [`expand_rls_expression`] / [`CompiledRestriction::parse_with_context`]
/// only when the condition and template can be resolved from the session
/// parameters and supplied [`RlsTemplate`] definitions; unknown templates,
/// conditions or placeholders stay fail-closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowRestriction {
    pub role: String,
    pub object: String,
    pub expression: String,
}

/// A named RLS access-restriction template (`#Имя(...)`) used for expanding
/// template scripts decoded from CONFIG role resources.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RlsTemplate {
    /// Template name without parentheses, for example `ДляОбъекта`.
    pub name: String,
    /// Named parameters from the template signature, for example `ПолеОбъекта`.
    pub params: Vec<String>,
    /// Template source (predicate or preprocessor script).
    pub body: String,
}

impl RlsTemplate {
    pub fn new(
        name: impl Into<String>,
        params: Vec<String>,
        body: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            params,
            body: body.into(),
        }
    }

    /// Builds a template from a `Name(param1, param2)` signature and body.
    pub fn from_signature(signature: &str, body: impl Into<String>) -> Self {
        let signature = signature.trim();
        let (name, params) = if let Some(open) = signature.find('(') {
            let name = signature[..open].trim().to_string();
            let rest = signature[open + 1..]
                .trim_end()
                .trim_end_matches(')')
                .trim();
            let params = if rest.is_empty() {
                Vec::new()
            } else {
                rest.split(',')
                    .map(|p| p.trim().to_string())
                    .filter(|p| !p.is_empty())
                    .collect()
            };
            (name, params)
        } else {
            (signature.to_string(), Vec::new())
        };
        Self {
            name,
            params,
            body: body.into(),
        }
    }

    /// Converts a template decoded from a CONFIG role resource.
    pub fn from_role_template(template: &super::config_headers::RoleRlsTemplate) -> Self {
        Self {
            name: template.name.clone(),
            params: template.params.clone(),
            body: template.body.clone(),
        }
    }
}

impl From<&super::config_headers::RoleRlsTemplate> for RlsTemplate {
    fn from(template: &super::config_headers::RoleRlsTemplate) -> Self {
        Self::from_role_template(template)
    }
}

impl From<super::config_headers::RoleRlsTemplate> for RlsTemplate {
    fn from(template: super::config_headers::RoleRlsTemplate) -> Self {
        Self::from_role_template(&template)
    }
}

fn is_guid_file_base(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (idx, byte) in bytes.iter().enumerate() {
        if matches!(idx, 8 | 13 | 18 | 23) {
            if *byte != b'-' {
                return false;
            }
        } else if !byte.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

fn merge_named_role_rls_template(
    by_name: &mut BTreeMap<String, Option<RlsTemplate>>,
    converted: RlsTemplate,
) {
    let key = converted.name.trim().to_lowercase();
    if key.is_empty() {
        return;
    }
    match by_name.get_mut(&key) {
        None => {
            by_name.insert(key, Some(converted));
        }
        Some(slot) => {
            if let Some(existing) = slot {
                if existing.params != converted.params || existing.body != converted.body {
                    // Same-named templates with different bodies are ambiguous:
                    // drop the name so expansion stays fail-closed.
                    *slot = None;
                }
            }
        }
    }
}

fn merge_role_rls_templates(
    by_name: &mut BTreeMap<String, Option<RlsTemplate>>,
    templates: &[super::config_headers::RoleRlsTemplate],
) {
    for template in templates {
        if template.name.trim().is_empty() {
            continue;
        }
        merge_named_role_rls_template(by_name, RlsTemplate::from_role_template(template));
    }
}

/// Builds the effective RLS templates from the role template declarations
/// stored in a loaded configuration ([`Configuration::rls_templates`]).
///
/// Applies the same ambiguity rule as [`rls_templates_from_role_resources`]:
/// same-named templates (case-insensitive) with different parameters or
/// bodies are omitted so expansion can never pick an arbitrary definition.
pub fn rls_templates_from_configuration(config: &Configuration) -> Vec<RlsTemplate> {
    let mut by_name: BTreeMap<String, Option<RlsTemplate>> = BTreeMap::new();
    for template in config.rls_templates() {
        if template.name.trim().is_empty() {
            continue;
        }
        merge_named_role_rls_template(
            &mut by_name,
            RlsTemplate::new(
                template.name.clone(),
                template.params.clone(),
                template.body.clone(),
            ),
        );
    }
    by_name.into_values().flatten().collect()
}

/// Extracts RLS access-restriction templates from decoded CONFIG role
/// resources (`<role_guid>.0` filenames with [`super::loader::V8Value`]
/// payloads).
///
/// Same-named templates with different bodies/parameters are omitted so that
/// expansion can never pick an arbitrary definition.
pub fn rls_templates_from_role_resources<I>(resources: I) -> Vec<RlsTemplate>
where
    I: IntoIterator<Item = (String, super::loader::V8Value)>,
{
    let mut by_name: BTreeMap<String, Option<RlsTemplate>> = BTreeMap::new();
    let mut seen: BTreeMap<String, super::loader::V8Value> = BTreeMap::new();
    for (filename, value) in resources {
        let Some(base) = filename.strip_suffix(".0") else {
            continue;
        };
        if !is_guid_file_base(base) {
            continue;
        }
        // Avoid parsing the same role resource twice if the caller passes
        // duplicates (last occurrence wins, as in a file store).
        seen.insert(filename.to_ascii_lowercase(), value);
    }
    for value in seen.values() {
        let rights = super::config_headers::RoleRightsFile::parse(value);
        merge_role_rls_templates(&mut by_name, &rights.templates);
    }
    by_name.into_values().flatten().collect()
}

/// Role metadata GUIDs (lower-case) declared by a loaded configuration.
pub fn role_guids_from_configuration(config: &Configuration) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |guid: &str| {
        let guid = guid.trim().to_ascii_lowercase();
        if !guid.is_empty() && !out.iter().any(|existing| existing == &guid) {
            out.push(guid);
        }
    };
    for meta in &config.metadata_refs {
        if meta.kind_code != ROLE_METADATA_KIND_CODE || meta.name.trim().is_empty() {
            continue;
        }
        push(&meta.guid);
    }
    for extras in config.object_extras.values() {
        for rights in &extras.rights {
            push(&rights.role_guid);
        }
    }
    out
}

/// Decodes RLS templates from raw CONFIG file-store entries (`CONFIG` table
/// rows / `.cf` entries / `.dt` `Config` folder). Only `<role_guid>.0`
/// resources whose base GUID is one of `role_guids` are decoded.
pub fn rls_templates_from_config_entries(
    entries: &[crate::storage::dt::DtEntry],
    role_guids: &[String],
) -> Vec<RlsTemplate> {
    if role_guids.is_empty() || entries.is_empty() {
        return Vec::new();
    }
    let wanted: BTreeMap<String, ()> = role_guids
        .iter()
        .map(|guid| (guid.trim().to_ascii_lowercase(), ()))
        .collect();
    let mut resources: Vec<(String, super::loader::V8Value)> = Vec::new();
    let mut seen: BTreeMap<String, ()> = BTreeMap::new();
    for entry in entries {
        let Some(base) = entry.name.strip_suffix(".0") else {
            continue;
        };
        if !is_guid_file_base(base) {
            continue;
        }
        let base_key = base.to_ascii_lowercase();
        let key = entry.name.to_ascii_lowercase();
        if !wanted.contains_key(&base_key) || seen.contains_key(&key) {
            continue;
        }
        let Some(cf) = crate::meta::loader::decode_config_file(entry.name.clone(), &entry.data)
        else {
            continue;
        };
        seen.insert(key, ());
        resources.push((entry.name.clone(), cf.value));
    }
    rls_templates_from_role_resources(resources)
}

/// Extra context used when expanding 1C RLS template scripts.
///
/// 1C templates can refer to two built-in textual placeholders that are not
/// declared in the template signature:
/// * `#ИмяТекущейТаблицы` (filled from `table_name` when known);
/// * `#ИмяТекущегоПраваДоступа` (the right being checked; access restrictions
///   evaluated by this module are read restrictions, so it defaults to
///   `Чтение`).
///
/// Missing `table_name` leaves the placeholder unresolved, which makes the
/// affected condition fail closed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RlsExpansionContext<'a> {
    pub table_name: Option<&'a str>,
    pub right: Option<&'a str>,
}

impl<'a> RlsExpansionContext<'a> {
    pub fn with_table_name(table_name: &'a str) -> Self {
        Self {
            table_name: Some(table_name),
            right: None,
        }
    }

    fn right_text(&self) -> &'a str {
        self.right.unwrap_or("Чтение")
    }
}

/// Compiled RLS predicate.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledRestriction {
    ast: RlsExpr,
}

impl CompiledRestriction {
    /// Parses an RLS expression. Invalid syntax is an error and must not be
    /// stored or evaluated as "allow".
    ///
    /// Template scripts (`#Если ...`, `#Имя(...)`) are rejected here because
    /// they need session parameters/template definitions; use
    /// [`Self::parse_with_context`] to expand and parse them.
    pub fn parse(expression: &str) -> Result<CompiledRestriction, String> {
        let cleaned = strip_rls_comments(expression)?;
        let tokens = rls_tokenize(&cleaned)?;
        if tokens.is_empty() {
            return Err("empty row restriction expression".to_string());
        }
        let mut parser = RlsParser { tokens, pos: 0 };
        // Optional leading `ГДЕ` / `WHERE` (1C stores RLS predicates with it).
        if let Some(token) = parser.peek() {
            if rls_is_kw(token, &["где", "where"]) {
                parser.pos += 1;
            }
        }
        let ast = parser.parse_or()?;
        if parser.pos < parser.tokens.len() {
            return Err(format!(
                "unexpected token after expression: {}",
                parser.describe_current()
            ));
        }
        Ok(CompiledRestriction { ast })
    }

    /// Same as [`Self::parse_with_context`] with extra template-expansion
    /// context (`#ИмяТекущейТаблицы` / `#ИмяТекущегоПраваДоступа`).
    pub fn parse_with_context_names(
        expression: &str,
        parameters: &BTreeMap<String, Value>,
        templates: &[RlsTemplate],
        context: &RlsExpansionContext<'_>,
    ) -> Result<CompiledRestriction, String> {
        let expanded =
            expand_rls_expression_with_context(expression, parameters, templates, context)?;
        Self::parse(&expanded)
    }

    /// Expands preprocessor directives and simple template calls using
    /// `parameters` and `templates`, then parses the resulting predicate.
    ///
    /// Unknown templates/placeholders and conditions that cannot be decided
    /// (for example a missing session parameter) are errors, never "allow".
    pub fn parse_with_context(
        expression: &str,
        parameters: &BTreeMap<String, Value>,
        templates: &[RlsTemplate],
    ) -> Result<CompiledRestriction, String> {
        Self::parse_with_context_names(
            expression,
            parameters,
            templates,
            &RlsExpansionContext::default(),
        )
    }

    /// Alias for [`Self::parse_with_context`].
    pub fn parse_expanded(
        expression: &str,
        parameters: &BTreeMap<String, Value>,
        templates: &[RlsTemplate],
    ) -> Result<CompiledRestriction, String> {
        Self::parse_with_context(expression, parameters, templates)
    }

    /// Evaluates the predicate against a row (`lowercase field -> value`)
    /// without session parameters. `&Параметр` operands are unknown and never
    /// allow a row. Missing fields/unknown comparisons evaluate to `false`.
    pub fn matches(&self, fields: &BTreeMap<String, Value>) -> bool {
        self.matches_with_params(fields, &BTreeMap::new())
    }

    /// Evaluates the predicate against a row with session parameter values for
    /// `&Параметр` operands. Missing parameters make comparisons unknown and
    /// never allow a row (fail-closed).
    pub fn matches_with_params(
        &self,
        fields: &BTreeMap<String, Value>,
        params: &BTreeMap<String, Value>,
    ) -> bool {
        matches!(self.ast.eval(fields, params), Some(true))
    }
}

/// Parses and evaluates a restriction on one row in a single call.
pub fn row_matches_restriction(expression: &str, fields: &BTreeMap<String, Value>) -> bool {
    row_matches_restriction_with_params(expression, fields, &BTreeMap::new())
}

/// Parses and evaluates a restriction on one row with session parameters.
pub fn row_matches_restriction_with_params(
    expression: &str,
    fields: &BTreeMap<String, Value>,
    params: &BTreeMap<String, Value>,
) -> bool {
    match CompiledRestriction::parse(expression) {
        Ok(compiled) => compiled.matches_with_params(fields, params),
        Err(_) => false,
    }
}

/// Expands a restriction script with `parameters`/`templates` and evaluates
/// it on one row. Any expansion/parse error is fail-closed (`false`).
pub fn row_matches_restriction_with_context(
    expression: &str,
    fields: &BTreeMap<String, Value>,
    params: &BTreeMap<String, Value>,
    templates: &[RlsTemplate],
) -> bool {
    row_matches_restriction_with_context_names(
        expression,
        fields,
        params,
        templates,
        &RlsExpansionContext::default(),
    )
}

/// Like [`row_matches_restriction_with_context`] with table/right context for
/// the built-in template placeholders. Errors stay fail-closed.
pub fn row_matches_restriction_with_context_names(
    expression: &str,
    fields: &BTreeMap<String, Value>,
    params: &BTreeMap<String, Value>,
    templates: &[RlsTemplate],
    context: &RlsExpansionContext<'_>,
) -> bool {
    match CompiledRestriction::parse_with_context_names(expression, params, templates, context) {
        Ok(compiled) => compiled.matches_with_params(fields, params),
        Err(_) => false,
    }
}

/// `true` when at least one restriction allows the row. An empty restriction
/// list means unrestricted access.
pub fn row_matches_any_restriction(
    expressions: &[String],
    fields: &BTreeMap<String, Value>,
) -> bool {
    row_matches_any_restriction_with_params(expressions, fields, &BTreeMap::new())
}

/// `true` when at least one restriction allows the row with session parameters.
pub fn row_matches_any_restriction_with_params(
    expressions: &[String],
    fields: &BTreeMap<String, Value>,
    params: &BTreeMap<String, Value>,
) -> bool {
    if expressions.is_empty() {
        return true;
    }
    expressions
        .iter()
        .any(|expr| row_matches_restriction_with_params(expr, fields, params))
}

/// Expands 1C RLS template scripts (`#Если ... #Тогда ... #Иначе ... #КонецЕсли`
/// and `#Имя(аргументы)` calls) into a plain predicate.
///
/// Only resolvable constructs are expanded:
/// * preprocessor conditions are evaluated against `parameters` using
///   comparisons, `И/ИЛИ/НЕ`, boolean literals and `СтрСодержит`;
/// * a template call is replaced by its body after substituting named
///   parameters (`#ПолеОбъекта`) and positional arguments (`#Параметр(1)`).
///
/// Unknown templates, unrecognised placeholders, unresolved conditions and
/// missing parameters return an error (callers treat it as fail-closed). The
/// expansion never turns an unknown template into an allow-all predicate.
pub fn expand_rls_expression(
    expression: &str,
    parameters: &BTreeMap<String, Value>,
    templates: &[RlsTemplate],
) -> Result<String, String> {
    expand_rls_expression_with_context(
        expression,
        parameters,
        templates,
        &RlsExpansionContext::default(),
    )
}

/// Same as [`expand_rls_expression`] with table/right context for the
/// built-in `#ИмяТекущейТаблицы` / `#ИмяТекущегоПраваДоступа` placeholders.
pub fn expand_rls_expression_with_context(
    expression: &str,
    parameters: &BTreeMap<String, Value>,
    templates: &[RlsTemplate],
    context: &RlsExpansionContext<'_>,
) -> Result<String, String> {
    let cleaned = strip_rls_comments(expression)?;
    if !has_hash_outside_strings(&cleaned)? {
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            return Err("empty row restriction expression".to_string());
        }
        return Ok(trimmed.to_string());
    }
    let expanded = expand_rls_script(&cleaned, parameters, templates, context, 0)?;
    if has_hash_outside_strings(&expanded)? {
        return Err(
            "unresolved RLS template macro or placeholder in expression".to_string(),
        );
    }
    let trimmed = expanded.trim();
    if trimmed.is_empty() {
        return Err("empty row restriction expression after expansion".to_string());
    }
    Ok(trimmed.to_string())
}

#[derive(Debug, Clone, PartialEq)]
enum RlsExpr {
    Or(Box<RlsExpr>, Box<RlsExpr>),
    And(Box<RlsExpr>, Box<RlsExpr>),
    Not(Box<RlsExpr>),
    Compare {
        left: RlsOperand,
        op: RlsCmpOp,
        right: RlsOperand,
    },
    In {
        left: RlsOperand,
        values: Vec<RlsOperand>,
        negated: bool,
    },
    IsNull {
        value: RlsOperand,
        negated: bool,
    },
    Truthy(RlsOperand),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RlsCmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Debug, Clone, PartialEq)]
enum RlsOperand {
    Literal(Value),
    Field(String),
    Param(String),
}

fn rls_lookup<'a>(fields: &'a BTreeMap<String, Value>, name: &str) -> Option<&'a Value> {
    let key = name.to_lowercase();
    if let Some(value) = fields.get(&key) {
        return Some(value);
    }
    if let Some(pos) = key.rfind('.') {
        if let Some(value) = fields.get(&key[pos + 1..]) {
            return Some(value);
        }
    }
    None
}

fn rls_lookup_param(params: &BTreeMap<String, Value>, name: &str) -> Option<Value> {
    let direct = name.trim().trim_start_matches('&');
    if let Some(value) = params.get(direct) {
        return Some(value.clone());
    }
    let wanted = direct.to_lowercase();
    if let Some(value) = params.get(&wanted) {
        return Some(value.clone());
    }
    if let Some((_, value)) = params.iter().find(|(key, _)| {
        key.trim().trim_start_matches('&').to_lowercase() == wanted
    }) {
        return Some(value.clone());
    }
    // `&Параметр.Поле`: look up the parameter and then fields of a Structure.
    if let Some((base, rest)) = direct.split_once('.') {
        let mut current = rls_lookup_param(params, base)?;
        for part in rest.split('.') {
            match current {
                Value::Structure(map) => {
                    let key = part.to_lowercase();
                    let found = map
                        .iter()
                        .find(|(name, _)| name.to_lowercase() == key)
                        .map(|(_, value)| value.clone());
                    current = found?;
                }
                _ => return None,
            }
        }
        return Some(current);
    }
    None
}

fn rls_operand_value(
    operand: &RlsOperand,
    fields: &BTreeMap<String, Value>,
    params: &BTreeMap<String, Value>,
) -> Option<Value> {
    match operand {
        RlsOperand::Literal(v) => Some(v.clone()),
        RlsOperand::Field(name) => rls_lookup(fields, name).cloned(),
        RlsOperand::Param(name) => rls_lookup_param(params, name),
    }
}

fn rls_is_unknown(value: &Value) -> bool {
    matches!(value, Value::Null | Value::Undefined)
}

/// `None` when either side is NULL/Undefined (unknown), otherwise equality.
fn rls_values_equal(a: &Value, b: &Value) -> Option<bool> {
    if rls_is_unknown(a) || rls_is_unknown(b) {
        return None;
    }
    let result = match (a, b) {
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => (x - y).abs() <= 1e-9,
        (Value::String(x), Value::String(y)) => x.to_lowercase() == y.to_lowercase(),
        (Value::Date(x), Value::Date(y))
        | (Value::Date(x), Value::String(y))
        | (Value::String(x), Value::Date(y)) => x == y,
        (Value::Ref(x), Value::Ref(y)) => {
            x.object.eq_ignore_ascii_case(&y.object) && x.key.eq_ignore_ascii_case(&y.key)
        }
        (Value::Ref(x), Value::String(s)) | (Value::String(s), Value::Ref(x)) => {
            s.eq_ignore_ascii_case(&x.key)
                || s.eq_ignore_ascii_case(&format!("{}.{}", x.object, x.key))
        }
        (Value::Number(x), Value::String(s)) | (Value::String(s), Value::Number(x)) => {
            s.trim()
                .replace(',', ".")
                .parse::<f64>()
                .map(|n| (n - x).abs() <= 1e-9)
                .unwrap_or(false)
        }
        // Ref compared with a number is not meaningful.
        (Value::Ref(_), Value::Number(_)) | (Value::Number(_), Value::Ref(_)) => false,
        _ => false,
    };
    Some(result)
}

/// Ordering comparison; `None` for unknown/incomparable values.
fn rls_values_order(a: &Value, b: &Value, op: RlsCmpOp) -> Option<bool> {
    if rls_is_unknown(a) || rls_is_unknown(b) {
        return None;
    }
    let ordering = match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.partial_cmp(y),
        (Value::String(x), Value::String(y)) => Some(x.to_lowercase().cmp(&y.to_lowercase())),
        (Value::Date(x), Value::Date(y)) => Some(x.cmp(y)),
        (Value::String(x), Value::Date(y)) => Some(x.cmp(y)),
        (Value::Date(x), Value::String(y)) => Some(x.cmp(y)),
        (Value::Ref(x), Value::Ref(y)) => Some(x.key.to_lowercase().cmp(&y.key.to_lowercase())),
        (Value::Ref(x), Value::String(s)) => {
            Some(x.key.to_lowercase().cmp(&s.to_lowercase()))
        }
        (Value::String(s), Value::Ref(x)) => {
            Some(s.to_lowercase().cmp(&x.key.to_lowercase()))
        }
        (Value::Bool(x), Value::Bool(y)) => Some(x.cmp(y)),
        _ => None,
    }?;
    Some(match op {
        RlsCmpOp::Eq => ordering == std::cmp::Ordering::Equal,
        RlsCmpOp::Ne => ordering != std::cmp::Ordering::Equal,
        RlsCmpOp::Lt => ordering == std::cmp::Ordering::Less,
        RlsCmpOp::Le => ordering != std::cmp::Ordering::Greater,
        RlsCmpOp::Gt => ordering == std::cmp::Ordering::Greater,
        RlsCmpOp::Ge => ordering != std::cmp::Ordering::Less,
    })
}

fn rls_compare(field_value: &Value, op: RlsCmpOp, other: &Value) -> Option<bool> {
    match op {
        RlsCmpOp::Eq => rls_values_equal(field_value, other),
        RlsCmpOp::Ne => rls_values_equal(field_value, other).map(|eq| !eq),
        _ => rls_values_order(field_value, other, op),
    }
}

impl RlsExpr {
    fn eval(
        &self,
        fields: &BTreeMap<String, Value>,
        params: &BTreeMap<String, Value>,
    ) -> Option<bool> {
        match self {
            RlsExpr::Or(a, b) => {
                match (a.eval(fields, params), b.eval(fields, params)) {
                    (Some(true), _) | (_, Some(true)) => Some(true),
                    (Some(false), Some(false)) => Some(false),
                    _ => None,
                }
            }
            RlsExpr::And(a, b) => {
                match (a.eval(fields, params), b.eval(fields, params)) {
                    (Some(false), _) | (_, Some(false)) => Some(false),
                    (Some(true), Some(true)) => Some(true),
                    _ => None,
                }
            }
            RlsExpr::Not(inner) => inner.eval(fields, params).map(|v| !v),
            RlsExpr::Compare { left, op, right } => {
                let left = rls_operand_value(left, fields, params)?;
                let right = rls_operand_value(right, fields, params)?;
                rls_compare(&left, *op, &right)
            }
            RlsExpr::In {
                left,
                values,
                negated,
            } => {
                let left = rls_operand_value(left, fields, params)?;
                if rls_is_unknown(&left) {
                    return None;
                }
                let mut unknown = false;
                let check = |right: &Value| -> Option<bool> {
                    match rls_values_equal(&left, right) {
                        Some(true) => Some(true),
                        Some(false) => Some(false),
                        None => None,
                    }
                };
                for operand in values {
                    let Some(right) = rls_operand_value(operand, fields, params) else {
                        unknown = true;
                        continue;
                    };
                    let candidates: Vec<Value> = match right {
                        Value::Array(items) => items,
                        other => vec![other],
                    };
                    for candidate in candidates {
                        match check(&candidate) {
                            Some(true) => return Some(!*negated),
                            Some(false) => {}
                            None => unknown = true,
                        }
                    }
                }
                if unknown {
                    None
                } else {
                    Some(*negated)
                }
            }
            RlsExpr::IsNull { value, negated } => {
                let value = rls_operand_value(value, fields, params)?;
                let is_null = rls_is_unknown(&value);
                Some(if *negated { !is_null } else { is_null })
            }
            RlsExpr::Truthy(operand) => {
                let value = rls_operand_value(operand, fields, params)?;
                match value {
                    Value::Bool(b) => Some(b),
                    _ => None,
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum RlsToken {
    Ident(String),
    String(String),
    Number(f64),
    Param(String),
    LParen,
    RParen,
    Comma,
    Plus,
    Op(RlsCmpOp),
}

fn rls_tokenize(text: &str) -> Result<Vec<RlsToken>, String> {
    let chars: Vec<char> = text.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        match c {
            '(' => {
                tokens.push(RlsToken::LParen);
                i += 1;
            }
            ')' => {
                tokens.push(RlsToken::RParen);
                i += 1;
            }
            ',' => {
                tokens.push(RlsToken::Comma);
                i += 1;
            }
            '+' => {
                tokens.push(RlsToken::Plus);
                i += 1;
            }
            '=' => {
                tokens.push(RlsToken::Op(RlsCmpOp::Eq));
                i += 1;
            }
            '<' => {
                if i + 1 < chars.len() && chars[i + 1] == '>' {
                    tokens.push(RlsToken::Op(RlsCmpOp::Ne));
                    i += 2;
                } else if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(RlsToken::Op(RlsCmpOp::Le));
                    i += 2;
                } else {
                    tokens.push(RlsToken::Op(RlsCmpOp::Lt));
                    i += 1;
                }
            }
            '>' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(RlsToken::Op(RlsCmpOp::Ge));
                    i += 2;
                } else {
                    tokens.push(RlsToken::Op(RlsCmpOp::Gt));
                    i += 1;
                }
            }
            '!' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(RlsToken::Op(RlsCmpOp::Ne));
                    i += 2;
                } else {
                    return Err("unexpected '!' (use '<>' for not equal)".to_string());
                }
            }
            '&' => {
                i += 1;
                while i < chars.len() && chars[i].is_whitespace() {
                    i += 1;
                }
                let start = i;
                if i < chars.len() && (chars[i].is_alphabetic() || chars[i] == '_') {
                    i += 1;
                    while i < chars.len()
                        && (chars[i].is_alphanumeric() || chars[i] == '_' || chars[i] == '.')
                    {
                        i += 1;
                    }
                }
                if i == start {
                    return Err("expected parameter name after '&'".to_string());
                }
                let name: String = chars[start..i].iter().collect();
                tokens.push(RlsToken::Param(name));
            }
            '#' => {
                return Err(
                    "RLS template scripts/macros are not supported in this expression"
                        .to_string(),
                );
            }
            '\'' | '"' => {
                let quote = c;
                i += 1;
                let mut s = String::new();
                let mut closed = false;
                while i < chars.len() {
                    let ch = chars[i];
                    if ch == quote {
                        if i + 1 < chars.len() && chars[i + 1] == quote {
                            s.push(quote);
                            i += 2;
                            continue;
                        }
                        i += 1;
                        closed = true;
                        break;
                    }
                    s.push(ch);
                    i += 1;
                }
                if !closed {
                    return Err("unterminated string literal".to_string());
                }
                tokens.push(RlsToken::String(s));
            }
            _ if c.is_ascii_digit()
                || (c == '-'
                    && i + 1 < chars.len()
                    && chars[i + 1].is_ascii_digit())
                || (c == '.'
                    && i + 1 < chars.len()
                    && chars[i + 1].is_ascii_digit()) =>
            {
                let start = i;
                if c == '-' {
                    i += 1;
                }
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
                if i < chars.len() && (chars[i] == '.' || chars[i] == ',') {
                    // 1C writes fractional numbers with a comma or dot; only
                    // treat as decimal when followed by digits.
                    if i + 1 < chars.len() && chars[i + 1].is_ascii_digit() {
                        i += 1;
                        while i < chars.len() && chars[i].is_ascii_digit() {
                            i += 1;
                        }
                    }
                }
                let raw: String = chars[start..i].iter().collect();
                let normalized = raw.replace(',', ".");
                let value: f64 = normalized
                    .parse()
                    .map_err(|_| format!("invalid number literal '{}'", raw))?;
                tokens.push(RlsToken::Number(value));
            }
            _ if c.is_alphabetic() || c == '_' => {
                let start = i;
                i += 1;
                while i < chars.len()
                    && (chars[i].is_alphanumeric() || chars[i] == '_' || chars[i] == '.')
                {
                    i += 1;
                }
                let ident: String = chars[start..i].iter().collect();
                tokens.push(RlsToken::Ident(ident));
            }
            other => {
                return Err(format!("unexpected character '{}'", other));
            }
        }
    }
    Ok(tokens)
}

fn rls_ident_keyword(token: &RlsToken) -> Option<String> {
    match token {
        RlsToken::Ident(name) => Some(name.to_lowercase()),
        _ => None,
    }
}

fn rls_is_kw(token: &RlsToken, words: &[&str]) -> bool {
    rls_ident_keyword(token)
        .map(|k| words.iter().any(|w| *w == k))
        .unwrap_or(false)
}

fn describe_token(token: &RlsToken) -> String {
    match token {
        RlsToken::Ident(s) => format!("'{}'", s),
        RlsToken::String(s) => format!("\"{}\"", s),
        RlsToken::Number(n) => format!("{}", n),
        RlsToken::Param(s) => format!("&{}", s),
        RlsToken::LParen => "'('".to_string(),
        RlsToken::RParen => "')'".to_string(),
        RlsToken::Comma => "','".to_string(),
        RlsToken::Plus => "'+'".to_string(),
        RlsToken::Op(op) => format!(
            "'{}'",
            match op {
                RlsCmpOp::Eq => "=",
                RlsCmpOp::Ne => "<>",
                RlsCmpOp::Lt => "<",
                RlsCmpOp::Le => "<=",
                RlsCmpOp::Gt => ">",
                RlsCmpOp::Ge => ">=",
            }
        ),
    }
}

struct RlsParser {
    tokens: Vec<RlsToken>,
    pos: usize,
}

impl RlsParser {
    fn peek(&self) -> Option<&RlsToken> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<RlsToken> {
        let token = self.tokens.get(self.pos).cloned();
        if token.is_some() {
            self.pos += 1;
        }
        token
    }

    fn describe_current(&self) -> String {
        self.peek()
            .map(describe_token)
            .unwrap_or_else(|| "end of expression".to_string())
    }

    fn parse_or(&mut self) -> Result<RlsExpr, String> {
        let mut left = self.parse_and()?;
        while let Some(token) = self.peek() {
            if rls_is_kw(token, &["или", "or"]) {
                self.pos += 1;
                let right = self.parse_and()?;
                left = RlsExpr::Or(Box::new(left), Box::new(right));
            } else {
                break;
            }
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<RlsExpr, String> {
        let mut left = self.parse_not()?;
        while let Some(token) = self.peek() {
            if rls_is_kw(token, &["и", "and"]) {
                self.pos += 1;
                let right = self.parse_not()?;
                left = RlsExpr::And(Box::new(left), Box::new(right));
            } else {
                break;
            }
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> Result<RlsExpr, String> {
        if let Some(token) = self.peek() {
            if rls_is_kw(token, &["не", "not"]) {
                self.pos += 1;
                let inner = self.parse_not()?;
                return Ok(RlsExpr::Not(Box::new(inner)));
            }
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<RlsExpr, String> {
        if matches!(self.peek(), Some(RlsToken::LParen)) {
            self.pos += 1;
            // Allow a wrapped `(ГДЕ ...)` expression as well.
            if let Some(token) = self.peek() {
                if rls_is_kw(token, &["где", "where"]) {
                    self.pos += 1;
                }
            }
            let expr = self.parse_or()?;
            match self.next() {
                Some(RlsToken::RParen) => Ok(expr),
                _ => Err("expected ')'".to_string()),
            }
        } else {
            self.parse_predicate()
        }
    }

    fn parse_operand(&mut self) -> Result<RlsOperand, String> {
        let Some(token) = self.next() else {
            return Err("expected a value, got end of expression".to_string());
        };
        match token {
            RlsToken::String(s) => Ok(RlsOperand::Literal(Value::String(s))),
            RlsToken::Number(n) => Ok(RlsOperand::Literal(Value::Number(n))),
            RlsToken::Param(name) => Ok(RlsOperand::Param(name)),
            RlsToken::Ident(name) => {
                let lower = name.to_lowercase();
                match lower.as_str() {
                    "истина" | "true" | "да" => {
                        Ok(RlsOperand::Literal(Value::Bool(true)))
                    }
                    "ложь" | "false" | "нет" => {
                        Ok(RlsOperand::Literal(Value::Bool(false)))
                    }
                    "null" => Ok(RlsOperand::Literal(Value::Null)),
                    "неопределено" | "undefined" => {
                        Ok(RlsOperand::Literal(Value::Undefined))
                    }
                    "датавремя" | "datetime"
                        if matches!(self.peek(), Some(RlsToken::LParen)) =>
                    {
                        let date = self.parse_datetime_literal()?;
                        Ok(RlsOperand::Literal(Value::Date(date)))
                    }
                    _ => Ok(RlsOperand::Field(name)),
                }
            }
            other => Err(format!("expected a value, got {}", describe_token(&other))),
        }
    }

    fn parse_datetime_literal(&mut self) -> Result<String, String> {
        // Current token is '('.
        self.pos += 1;
        let mut nums: Vec<i64> = Vec::new();
        loop {
            match self.next() {
                Some(RlsToken::Number(n)) if n.fract() == 0.0 => nums.push(n as i64),
                Some(RlsToken::Comma) => continue,
                Some(RlsToken::RParen) => break,
                Some(other) => {
                    return Err(format!(
                        "expected a number in ДАТАВРЕМЯ(...), got {}",
                        describe_token(&other)
                    ))
                }
                None => return Err("unterminated ДАТАВРЕМЯ(...)".to_string()),
            }
        }
        if nums.len() < 3 || nums.len() > 6 {
            return Err("ДАТАВРЕМЯ(...) expects 3 to 6 numeric arguments".to_string());
        }
        let (year, month, day) = (nums[0], nums[1], nums[2]);
        let hour = nums.get(3).copied().unwrap_or(0);
        let minute = nums.get(4).copied().unwrap_or(0);
        let second = nums.get(5).copied().unwrap_or(0);
        Ok(format!(
            "{:02}.{:02}.{:04} {:02}:{:02}:{:02}",
            day, month, year, hour, minute, second
        ))
    }

    fn expect_field_like(&mut self, left: &RlsOperand) -> Result<RlsExpr, String> {
        match left {
            RlsOperand::Field(name) => {
                Err(format!("expected an operator after field '{}'", name))
            }
            _ => Ok(RlsExpr::Truthy(left.clone())),
        }
    }

    fn parse_predicate(&mut self) -> Result<RlsExpr, String> {
        let left = self.parse_operand()?;
        let Some(token) = self.peek().cloned() else {
            return self.expect_field_like(&left);
        };
        // `operand IS NULL` / `operand IS NOT NULL`.
        if rls_is_kw(&token, &["есть", "is"]) {
            self.pos += 1;
            let mut negated = false;
            if let Some(next) = self.peek() {
                if rls_is_kw(next, &["не", "not"]) {
                    self.pos += 1;
                    negated = true;
                }
            }
            self.expect_null()?;
            return Ok(RlsExpr::IsNull {
                value: left,
                negated,
            });
        }
        // `operand NOT IN (...)` / `operand IS NOT NULL`.
        if rls_is_kw(&token, &["не", "not"]) {
            let save = self.pos;
            self.pos += 1;
            match self.peek() {
                Some(next) if rls_is_kw(next, &["есть", "is"]) => {
                    self.pos += 1;
                    self.expect_null()?;
                    return Ok(RlsExpr::IsNull {
                        value: left,
                        negated: true,
                    });
                }
                Some(next) if rls_is_kw(next, &["в", "in"]) => {
                    self.pos += 1;
                    let values = self.parse_operand_list()?;
                    return Ok(RlsExpr::In {
                        left,
                        values,
                        negated: true,
                    });
                }
                _ => {
                    self.pos = save;
                }
            }
            return self.expect_field_like(&left);
        }
        // `operand IN (...)`.
        if rls_is_kw(&token, &["в", "in"]) {
            self.pos += 1;
            let values = self.parse_operand_list()?;
            return Ok(RlsExpr::In {
                left,
                values,
                negated: false,
            });
        }
        if let RlsToken::Op(op) = token {
            self.pos += 1;
            let right = self.parse_operand()?;
            return Ok(RlsExpr::Compare { left, op, right });
        }
        self.expect_field_like(&left)
    }

    fn parse_operand_list(&mut self) -> Result<Vec<RlsOperand>, String> {
        match self.next() {
            Some(RlsToken::LParen) => {}
            _ => return Err("expected '(' after В/IN".to_string()),
        }
        let mut values = Vec::new();
        loop {
            match self.peek() {
                Some(RlsToken::RParen) => {
                    self.pos += 1;
                    if values.is_empty() {
                        return Err("empty value list in В/IN".to_string());
                    }
                    break;
                }
                Some(_) => {
                    values.push(self.parse_operand()?);
                    match self.next() {
                        Some(RlsToken::Comma) => continue,
                        Some(RlsToken::RParen) => break,
                        Some(other) => {
                            return Err(format!(
                                "expected ',' or ')' in value list, got {}",
                                describe_token(&other)
                            ))
                        }
                        None => return Err("unterminated value list".to_string()),
                    }
                }
                None => return Err("unterminated value list".to_string()),
            }
        }
        Ok(values)
    }

    fn expect_null(&mut self) -> Result<(), String> {
        match self.next() {
            Some(RlsToken::Ident(name)) if name.eq_ignore_ascii_case("null") => Ok(()),
            Some(other) => Err(format!("expected NULL, got {}", describe_token(&other))),
            None => Err("expected NULL, got end of expression".to_string()),
        }
    }
}

// ---- RLS template script expansion ----------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RlsBranchStop {
    ElseIf,
    Else,
    EndIf,
}

fn copy_rls_string(chars: &[char], start: usize) -> Result<(String, usize), String> {
    let quote = chars[start];
    let mut out = String::new();
    out.push(quote);
    let mut i = start + 1;
    let mut closed = false;
    while i < chars.len() {
        let ch = chars[i];
        out.push(ch);
        if ch == quote {
            if i + 1 < chars.len() && chars[i + 1] == quote {
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            i += 1;
            closed = true;
            break;
        }
        i += 1;
    }
    if !closed {
        return Err("unterminated string literal".to_string());
    }
    Ok((out, i))
}

fn strip_rls_comments(text: &str) -> Result<String, String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' || c == '"' {
            let (literal, next) = copy_rls_string(&chars, i)?;
            out.push_str(&literal);
            i = next;
        } else if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            i += 2;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else {
            out.push(c);
            i += 1;
        }
    }
    Ok(out)
}

fn has_hash_outside_strings(text: &str) -> Result<bool, String> {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' || c == '"' {
            let (_, next) = copy_rls_string(&chars, i)?;
            i = next;
        } else if c == '#' {
            return Ok(true);
        } else {
            i += 1;
        }
    }
    Ok(false)
}

fn parse_hash_word(chars: &[char], hash_idx: usize) -> (String, usize) {
    let mut i = hash_idx + 1;
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    let start = i;
    while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
        i += 1;
    }
    let word: String = chars[start..i].iter().collect();
    (word, i)
}

fn find_directive_terminator(
    chars: &[char],
    start: usize,
    targets: &[&str],
) -> Result<(String, usize), String> {
    let mut i = start;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' || c == '"' {
            let (_, next) = copy_rls_string(chars, i)?;
            i = next;
            continue;
        }
        if c != '#' {
            i += 1;
            continue;
        }
        let (word, after) = parse_hash_word(chars, i);
        if word.is_empty() {
            return Err("unexpected '#' in RLS template script".to_string());
        }
        let lower = word.to_lowercase();
        if targets.iter().any(|t| *t == lower) {
            let raw: String = chars[start..i].iter().collect();
            return Ok((raw, after));
        }
        if matches!(
            lower.as_str(),
            "если" | "if" | "конецесли" | "endif" | "иначе" | "else" | "иначеесли" | "elsif" | "elseif"
        ) {
            return Err(format!(
                "expected #Тогда/#Then in preprocessor condition, got #{}",
                word
            ));
        }
        i = after;
    }
    Err("preprocessor condition without #Тогда/#Then".to_string())
}

fn scan_until_rls_branch_stop(
    chars: &[char],
    start: usize,
) -> Result<(usize, usize, RlsBranchStop, usize), String> {
    let mut i = start;
    let mut depth = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' || c == '"' {
            let (_, next) = copy_rls_string(chars, i)?;
            i = next;
            continue;
        }
        if c != '#' {
            i += 1;
            continue;
        }
        let (word, after) = parse_hash_word(chars, i);
        if word.is_empty() {
            return Err("unexpected '#' in RLS template script".to_string());
        }
        let lower = word.to_lowercase();
        match lower.as_str() {
            "если" | "if" => {
                depth += 1;
                i = after;
            }
            "конецесли" | "endif" => {
                if depth == 0 {
                    return Ok((start, i, RlsBranchStop::EndIf, after));
                }
                depth -= 1;
                i = after;
            }
            "иначеесли" | "elsif" | "elseif" => {
                if depth == 0 {
                    return Ok((start, i, RlsBranchStop::ElseIf, after));
                }
                i = after;
            }
            "иначе" | "else" => {
                if depth == 0 {
                    return Ok((start, i, RlsBranchStop::Else, after));
                }
                i = after;
            }
            _ => {
                i = after;
            }
        }
    }
    Err("preprocessor block without #КонецЕсли/#EndIf".to_string())
}

fn parse_template_args(chars: &[char], lparen: usize) -> Result<(Vec<String>, usize), String> {
    let mut raw_args: Vec<String> = Vec::new();
    let mut i = lparen + 1;
    let mut arg_start = i;
    let mut depth = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' || c == '"' {
            let (_, next) = copy_rls_string(chars, i)?;
            i = next;
            continue;
        }
        match c {
            '(' => {
                depth += 1;
                i += 1;
            }
            ')' => {
                if depth == 0 {
                    let raw: String = chars[arg_start..i].iter().collect();
                    raw_args.push(raw);
                    i += 1;
                    if raw_args.len() == 1 && raw_args[0].trim().is_empty() {
                        return Ok((Vec::new(), i));
                    }
                    let args = raw_args
                        .into_iter()
                        .map(|arg| template_arg_value(arg.trim()))
                        .collect();
                    return Ok((args, i));
                }
                depth -= 1;
                i += 1;
            }
            ',' if depth == 0 => {
                let raw: String = chars[arg_start..i].iter().collect();
                raw_args.push(raw);
                i += 1;
                arg_start = i;
            }
            _ => {
                i += 1;
            }
        }
    }
    Err("unterminated template argument list".to_string())
}

fn template_arg_value(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    if chars.len() >= 2
        && (chars[0] == '"' || chars[0] == '\'')
        && chars[chars.len() - 1] == chars[0]
    {
        let quote = chars[0];
        let inner: String = chars[1..chars.len() - 1].iter().collect();
        return inner.replace(&format!("{q}{q}", q = quote), &quote.to_string());
    }
    raw.to_string()
}

fn rls_quote_string(text: &str) -> String {
    format!("\"{}\"", text.replace('"', "\"\""))
}

fn rls_builtin_placeholder(lower: &str, context: &RlsExpansionContext<'_>) -> Option<String> {
    match lower {
        "имятекущейтаблицы" | "currenttablename" => context
            .table_name
            .filter(|name| !name.trim().is_empty())
            .map(str::to_string),
        "имятекущегоправадоступа" | "currentaccessright" | "currentright" => {
            Some(context.right_text().to_string())
        }
        _ => None,
    }
}

fn substitute_template_body(
    body: &str,
    template: &RlsTemplate,
    args: &[String],
    context: &RlsExpansionContext<'_>,
) -> Result<String, String> {
    let chars: Vec<char> = body.chars().collect();
    let param_index: BTreeMap<String, usize> = template
        .params
        .iter()
        .enumerate()
        .map(|(idx, name)| (name.to_lowercase(), idx))
        .collect();
    let mut out = String::with_capacity(body.len());
    let mut i = 0usize;
    let mut quote: Option<char> = None;
    let push_arg = |out: &mut String, value: &str, quote: Option<char>| {
        if let Some(q) = quote {
            out.push_str(&value.replace(q, &format!("{q}{q}")));
        } else {
            out.push_str(value);
        }
    };
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = quote {
            if c == q {
                if chars.get(i + 1) == Some(&q) {
                    out.push(q);
                    out.push(q);
                    i += 2;
                    continue;
                }
                quote = None;
                out.push(c);
                i += 1;
                continue;
            }
        } else if c == '\'' || c == '"' {
            quote = Some(c);
            out.push(c);
            i += 1;
            continue;
        }
        if c != '#' {
            out.push(c);
            i += 1;
            continue;
        }
        let (word, after) = parse_hash_word(&chars, i);
        if word.is_empty() {
            out.push('#');
            i += 1;
            continue;
        }
        let lower = word.to_lowercase();
        if lower == "параметр" || lower == "parameter" {
            let mut j = after;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if chars.get(j) == Some(&'(') {
                j += 1;
                while j < chars.len() && chars[j].is_whitespace() {
                    j += 1;
                }
                let start = j;
                while j < chars.len() && chars[j].is_ascii_digit() {
                    j += 1;
                }
                let number: String = chars[start..j].iter().collect();
                while j < chars.len() && chars[j].is_whitespace() {
                    j += 1;
                }
                if !number.is_empty() && chars.get(j) == Some(&')') {
                    let idx: usize = number
                        .parse()
                        .map_err(|_| format!("invalid template parameter number '{}'", number))?;
                    if idx == 0 {
                        return Err(format!(
                            "template '{}' parameter number must start at 1",
                            template.name
                        ));
                    }
                    let Some(value) = args.get(idx - 1) else {
                        return Err(format!(
                            "template '{}' parameter #{} is not provided",
                            template.name, number
                        ));
                    };
                    push_arg(&mut out, value, quote);
                    i = j + 1;
                    continue;
                }
            }
            return Err(format!(
                "unsupported placeholder '#{}' in template '{}'",
                word, template.name
            ));
        }
        if let Some(idx) = param_index.get(&lower) {
            let Some(value) = args.get(*idx) else {
                return Err(format!(
                    "template '{}' parameter '{}' is not provided",
                    template.name, word
                ));
            };
            push_arg(&mut out, value, quote);
            i = after;
            continue;
        }
        if let Some(value) = rls_builtin_placeholder(&lower, context) {
            if let Some(q) = quote {
                out.push_str(&value.replace(q, &format!("{q}{q}")));
            } else {
                out.push_str(&rls_quote_string(&value));
            }
            i = after;
            continue;
        }
        // Leave unknown placeholders/directives for the script processor, which
        // only rejects them when the containing branch is selected.
        out.push('#');
        out.push_str(&word);
        i = after;
    }
    Ok(out)
}

fn expand_rls_script(
    text: &str,
    parameters: &BTreeMap<String, Value>,
    templates: &[RlsTemplate],
    context: &RlsExpansionContext<'_>,
    depth: usize,
) -> Result<String, String> {
    if depth > 32 {
        return Err("RLS template expansion is too deep".to_string());
    }
    let cleaned = strip_rls_comments(text)?;
    let chars: Vec<char> = cleaned.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' || c == '"' {
            let (literal, next) = copy_rls_string(&chars, i)?;
            out.push_str(&literal);
            i = next;
            continue;
        }
        if c != '#' {
            out.push(c);
            i += 1;
            continue;
        }
        let (word, after) = parse_hash_word(&chars, i);
        if word.is_empty() {
            return Err("unexpected '#' in RLS template script".to_string());
        }
        let lower = word.to_lowercase();
        match lower.as_str() {
            "если" | "if" => {
                let (cond_raw, after_then) = find_directive_terminator(
                    &chars,
                    after,
                    &["тогда", "then"],
                )?;
                if cond_raw.contains('#') {
                    return Err(format!(
                        "unresolved macro in preprocessor condition: {}",
                        cond_raw.trim()
                    ));
                }
                let mut branches: Vec<(Option<String>, String)> = Vec::new();
                let mut next_cond = Some(cond_raw);
                let mut cursor = after_then;
                loop {
                    let (body_start, body_end, stop, stop_after) =
                        scan_until_rls_branch_stop(&chars, cursor)?;
                    let body: String = chars[body_start..body_end].iter().collect();
                    branches.push((next_cond.take(), body));
                    match stop {
                        RlsBranchStop::ElseIf => {
                            let (cond, after_cond) = find_directive_terminator(
                                &chars,
                                stop_after,
                                &["тогда", "then"],
                            )?;
                            if cond.contains('#') {
                                return Err(format!(
                                    "unresolved macro in preprocessor condition: {}",
                                    cond.trim()
                                ));
                            }
                            next_cond = Some(cond);
                            cursor = after_cond;
                        }
                        RlsBranchStop::Else => {
                            next_cond = None;
                            cursor = stop_after;
                        }
                        RlsBranchStop::EndIf => {
                            cursor = stop_after;
                            break;
                        }
                    }
                }
                let mut chosen: Option<&str> = None;
                for (cond, body) in &branches {
                    match cond {
                        Some(cond) => {
                            if evaluate_rls_condition(cond, parameters)? {
                                chosen = Some(body.as_str());
                                break;
                            }
                        }
                        None => {
                            chosen = Some(body.as_str());
                            break;
                        }
                    }
                }
                if let Some(body) = chosen {
                    let expanded =
                        expand_rls_script(body, parameters, templates, context, depth)?;
                    out.push_str(&expanded);
                }
                i = cursor;
            }
            "иначе" | "else" | "иначеесли" | "elsif" | "elseif" | "конецесли"
            | "endif" | "тогда" | "then" => {
                return Err(format!(
                    "unexpected preprocessor directive #{} in RLS expression",
                    word
                ))
            }
            _ => {
                let mut j = after;
                while j < chars.len() && chars[j].is_whitespace() {
                    j += 1;
                }
                let (args, end) = if chars.get(j) == Some(&'(') {
                    parse_template_args(&chars, j)?
                } else {
                    (Vec::new(), after)
                };
                let (template_name, template_args): (String, &[String]) =
                    if lower == "шаблон" || lower == "template" {
                        let Some((first, rest)) = args.split_first() else {
                            return Err(
                                "explicit #Шаблон call requires a template name".to_string()
                            );
                        };
                        let name = first.trim();
                        if name.is_empty() {
                            return Err(
                                "explicit #Шаблон call requires a template name".to_string()
                            );
                        }
                        (name.to_string(), rest)
                    } else {
                        (word.clone(), args.as_slice())
                    };
                let wanted = template_name.to_lowercase();
                let Some(template) = templates
                    .iter()
                    .find(|t| t.name.to_lowercase() == wanted)
                else {
                    return Err(format!(
                        "unsupported RLS template '#{}'",
                        template_name
                    ));
                };
                let substituted = substitute_template_body(
                    &template.body,
                    template,
                    template_args,
                    context,
                )?;
                let expanded = expand_rls_script(
                    &substituted,
                    parameters,
                    templates,
                    context,
                    depth + 1,
                )?;
                out.push_str(&expanded);
                i = end;
            }
        }
    }
    Ok(out)
}

fn evaluate_rls_condition(
    condition: &str,
    parameters: &BTreeMap<String, Value>,
) -> Result<bool, String> {
    let cleaned = strip_rls_comments(condition)?;
    let tokens = rls_tokenize(&cleaned)?;
    if tokens.is_empty() {
        return Err("empty preprocessor condition".to_string());
    }
    let mut parser = RlsCondParser {
        tokens,
        pos: 0,
        parameters,
    };
    let value = parser.parse_or()?;
    if parser.pos < parser.tokens.len() {
        return Err(format!(
            "unexpected token in preprocessor condition: {}",
            parser.describe_current()
        ));
    }
    Ok(value)
}

fn known_value_ref(qualified: &str) -> Result<Value, String> {
    let parts: Vec<&str> = qualified
        .split('.')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    if parts.len() >= 3 {
        let object = parts[parts.len() - 2];
        let last = parts[parts.len() - 1].to_lowercase();
        if last == "пустаяссылка" || last == "emptyref" {
            return Ok(Value::Ref(crate::core::value::Ref::new(object, "")));
        }
        if parts[0].eq_ignore_ascii_case("перечисление")
            || parts[0].eq_ignore_ascii_case("enum")
        {
            return Ok(Value::Ref(crate::core::value::Ref::new(
                object,
                parts[parts.len() - 1],
            )));
        }
    }
    Err(format!(
        "unsupported Значение(...) argument '{}' in preprocessor condition",
        qualified
    ))
}

struct RlsCondParser<'a> {
    tokens: Vec<RlsToken>,
    pos: usize,
    parameters: &'a BTreeMap<String, Value>,
}

impl<'a> RlsCondParser<'a> {
    fn peek(&self) -> Option<&RlsToken> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<RlsToken> {
        let token = self.tokens.get(self.pos).cloned();
        if token.is_some() {
            self.pos += 1;
        }
        token
    }

    fn describe_current(&self) -> String {
        self.peek()
            .map(describe_token)
            .unwrap_or_else(|| "end of condition".to_string())
    }

    fn parse_or(&mut self) -> Result<bool, String> {
        let mut left = self.parse_and()?;
        while let Some(token) = self.peek() {
            if rls_is_kw(token, &["или", "or"]) {
                self.pos += 1;
                let right = self.parse_and()?;
                left = left || right;
            } else {
                break;
            }
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<bool, String> {
        let mut left = self.parse_not()?;
        while let Some(token) = self.peek() {
            if rls_is_kw(token, &["и", "and"]) {
                self.pos += 1;
                let right = self.parse_not()?;
                left = left && right;
            } else {
                break;
            }
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> Result<bool, String> {
        if let Some(token) = self.peek() {
            if rls_is_kw(token, &["не", "not"]) {
                self.pos += 1;
                return Ok(!self.parse_not()?);
            }
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<bool, String> {
        if matches!(self.peek(), Some(RlsToken::LParen)) {
            self.pos += 1;
            let value = self.parse_or()?;
            match self.next() {
                Some(RlsToken::RParen) => return Ok(value),
                _ => return Err("expected ')' in preprocessor condition".to_string()),
            }
        }
        if let Some(RlsToken::Ident(name)) = self.peek() {
            let lower = name.to_lowercase();
            if matches!(
                lower.as_str(),
                "стрсодержит" | "strcontains" | "стрначинаетсяс" | "strstartswith"
                    | "стрзаканчиваетсяна" | "strendswith"
            ) && matches!(self.tokens.get(self.pos + 1), Some(RlsToken::LParen))
            {
                let function = lower;
                self.pos += 1;
                return self.parse_condition_function(&function);
            }
        }
        let left = self.parse_condition_value()?;
        if let Some(RlsToken::Op(op)) = self.peek().cloned() {
            self.pos += 1;
            let right = self.parse_condition_value()?;
            return rls_compare(&left, op, &right).ok_or_else(|| {
                "cannot compare values in preprocessor condition".to_string()
            });
        }
        match left {
            Value::Bool(value) => Ok(value),
            _ => Err("preprocessor condition is not boolean".to_string()),
        }
    }

    fn parse_condition_value(&mut self) -> Result<Value, String> {
        let mut left = self.parse_condition_atom()?;
        while matches!(self.peek(), Some(RlsToken::Plus)) {
            self.pos += 1;
            let right = self.parse_condition_atom()?;
            left = match (left, right) {
                (Value::String(a), Value::String(b)) => Value::String(format!("{}{}", a, b)),
                (Value::Number(a), Value::Number(b)) => Value::Number(a + b),
                (Value::String(a), other) => {
                    Value::String(format!("{}{}", a, other.to_1c_string()))
                }
                (other, Value::String(b)) => {
                    Value::String(format!("{}{}", other.to_1c_string(), b))
                }
                _ => {
                    return Err(
                        "unsupported '+' operands in preprocessor condition".to_string()
                    )
                }
            };
        }
        Ok(left)
    }

    fn parse_condition_atom(&mut self) -> Result<Value, String> {
        let Some(token) = self.next() else {
            return Err("expected a value in preprocessor condition".to_string());
        };
        match token {
            RlsToken::String(s) => Ok(Value::String(s)),
            RlsToken::Number(n) => Ok(Value::Number(n)),
            RlsToken::Param(name) => rls_lookup_param(self.parameters, &name)
                .ok_or_else(|| format!("session parameter '&{}' is not set", name)),
            RlsToken::Ident(name) => {
                let lower = name.to_lowercase();
                match lower.as_str() {
                    "истина" | "true" | "да" => Ok(Value::Bool(true)),
                    "ложь" | "false" | "нет" => Ok(Value::Bool(false)),
                    "null" => Ok(Value::Null),
                    "неопределено" | "undefined" => Ok(Value::Undefined),
                    "значение" | "value"
                        if matches!(self.peek(), Some(RlsToken::LParen)) =>
                    {
                        self.pos += 1;
                        let target = match self.next() {
                            Some(RlsToken::Ident(target)) => target,
                            Some(other) => {
                                return Err(format!(
                                    "expected qualified name in Значение(), got {}",
                                    describe_token(&other)
                                ))
                            }
                            None => {
                                return Err(
                                    "unterminated Значение() in preprocessor condition"
                                        .to_string(),
                                )
                            }
                        };
                        match self.next() {
                            Some(RlsToken::RParen) => {}
                            Some(other) => {
                                return Err(format!(
                                    "expected ')' after Значение(...), got {}",
                                    describe_token(&other)
                                ))
                            }
                            None => {
                                return Err(
                                    "unterminated Значение() in preprocessor condition"
                                        .to_string(),
                                )
                            }
                        }
                        known_value_ref(&target)
                    }
                    _ => Err(format!(
                        "unsupported identifier '{}' in preprocessor condition",
                        name
                    )),
                }
            }
            other => Err(format!(
                "expected a value in preprocessor condition, got {}",
                describe_token(&other)
            )),
        }
    }

    fn parse_condition_function(&mut self, function: &str) -> Result<bool, String> {
        match self.next() {
            Some(RlsToken::LParen) => {}
            _ => return Err(format!("expected '(' after {}", function)),
        }
        let left = self.parse_condition_value()?;
        match self.next() {
            Some(RlsToken::Comma) => {}
            _ => return Err(format!("expected ',' in {} argument list", function)),
        }
        let right = self.parse_condition_value()?;
        match self.next() {
            Some(RlsToken::RParen) => {}
            _ => return Err(format!("expected ')' after {} arguments", function)),
        }
        let (Value::String(haystack), Value::String(needle)) = (left, right) else {
            return Err(format!(
                "{} expects string arguments in preprocessor condition",
                function
            ));
        };
        let result = match function {
            "стрсодержит" | "strcontains" => haystack.contains(&needle),
            "стрначинаетсяс" | "strstartswith" => haystack.starts_with(&needle),
            "стрзаканчиваетсяна" | "strendswith" => haystack.ends_with(&needle),
            _ => return Err(format!("unsupported condition function '{}'", function)),
        };
        Ok(result)
    }
}
/// A named set of rights.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Role {
    pub name: String,
    /// Metadata object name -> granted rights.
    pub objects: BTreeMap<String, BTreeSet<Right>>,
    /// Rights not tied to one object (administration, sessions, ...).
    pub global: BTreeSet<Right>,
    /// Object name -> row-level restriction expressions (RLS). Empty means
    /// rows of the object are not restricted.
    pub restrictions: BTreeMap<String, Vec<String>>,
}

impl Role {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            objects: BTreeMap::new(),
            global: BTreeSet::new(),
            restrictions: BTreeMap::new(),
        }
    }

    pub fn grant_object(&mut self, object: impl Into<String>, right: Right) -> &mut Self {
        self.objects.entry(object.into()).or_default().insert(right);
        self
    }

    pub fn revoke_object(&mut self, object: &str, right: Right) -> bool {
        let Some(rights) = self.objects.get_mut(object) else {
            return false;
        };
        let removed = rights.remove(&right);
        if rights.is_empty() {
            self.objects.remove(object);
        }
        removed
    }

    pub fn grant(&mut self, right: Right) -> &mut Self {
        self.global.insert(right);
        self
    }

    /// `true` when this role alone allows `right` on `object`.
    pub fn has_object_right(&self, object: &str, right: Right) -> bool {
        if self.global.contains(&Right::Administration) {
            return true;
        }
        if self.global.contains(&right) {
            return true;
        }
        self.object_rights(object)
            .map(|rights| rights.contains(&right))
            .unwrap_or(false)
    }

    fn object_rights(&self, object: &str) -> Option<&BTreeSet<Right>> {
        self.objects.get(object).or_else(|| {
            let wanted = object.to_lowercase();
            self.objects
                .iter()
                .find(|(name, _)| name.to_lowercase() == wanted)
                .map(|(_, rights)| rights)
        })
    }

    /// Row-level restriction expressions of this role for `object`
    /// (case-insensitive object lookup).
    pub fn row_restrictions(&self, object: &str) -> Vec<String> {
        let wanted = object.trim().to_lowercase();
        for (name, expressions) in &self.restrictions {
            if name.trim().to_lowercase() == wanted {
                return expressions.clone();
            }
        }
        Vec::new()
    }

    /// Adds a restriction expression (validated by [`CompiledRestriction::parse`]).
    pub fn add_restriction(&mut self, object: &str, expression: &str) -> Result<(), String> {
        let object = object.trim();
        if object.is_empty() {
            return Err("restriction object name must not be empty".to_string());
        }
        CompiledRestriction::parse(expression)?;
        let key = self
            .restrictions
            .keys()
            .find(|k| k.eq_ignore_ascii_case(object))
            .cloned()
            .unwrap_or_else(|| object.to_string());
        let list = self.restrictions.entry(key).or_default();
        if !list.iter().any(|e| e == expression) {
            list.push(expression.to_string());
        }
        Ok(())
    }

    pub fn has_restrictions(&self) -> bool {
        self.restrictions.values().any(|list| !list.is_empty())
    }
}

/// A user of the infobase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    pub name: String,
    pub full_name: String,
    /// Assigned role names.
    pub roles: Vec<String>,
    pub disabled: bool,
    /// PBKDF2-HMAC-SHA256 derived key as lowercase hex (empty: no password).
    pub password_hash: String,
    /// Per-user salt as lowercase hex (empty: no password).
    pub password_salt: String,
    /// PBKDF2 iteration count stored for the hash (0: no password).
    pub password_iterations: u32,
}

impl User {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            full_name: String::new(),
            roles: Vec::new(),
            disabled: false,
            password_hash: String::new(),
            password_salt: String::new(),
            password_iterations: 0,
        }
    }

    pub fn with_full_name(mut self, full_name: impl Into<String>) -> Self {
        self.full_name = full_name.into();
        self
    }

    pub fn with_role(mut self, role: impl Into<String>) -> Self {
        self.roles.push(role.into());
        self
    }

    pub fn with_password(mut self, password: &str) -> Self {
        self.set_password(password);
        self
    }

    pub fn disabled(mut self) -> Self {
        self.disabled = true;
        self
    }

    /// Sets (hashes) a password; an empty password clears it.
    pub fn set_password(&mut self, password: &str) {
        self.set_password_with_iterations(password, DEFAULT_PASSWORD_ITERATIONS);
    }

    /// Sets a password with an explicit PBKDF2 iteration count; an empty
    /// password clears the stored hash/salt.
    pub fn set_password_with_iterations(&mut self, password: &str, iterations: u32) {
        if password.is_empty() {
            self.clear_password();
            return;
        }
        let (hash, salt, iterations) = hash_password_with_iterations(password, iterations);
        self.password_hash = hash;
        self.password_salt = salt;
        self.password_iterations = iterations;
    }

    pub fn clear_password(&mut self) {
        self.password_hash.clear();
        self.password_salt.clear();
        self.password_iterations = 0;
    }

    pub fn has_password(&self) -> bool {
        !self.password_hash.is_empty()
    }

    /// Checks a password against the stored hash. A user without a stored
    /// password accepts any password (passwordless login as before).
    pub fn check_password(&self, password: &str) -> bool {
        verify_password(
            password,
            &self.password_hash,
            &self.password_salt,
            self.password_iterations,
        )
    }
}

/// Role/user management error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RightsError {
    EmptyName(&'static str),
    DuplicateRole(String),
    DuplicateUser(String),
    UnknownRole(String),
    UnknownUser(String),
    InvalidRestriction(String),
}

impl fmt::Display for RightsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RightsError::EmptyName(kind) => write!(f, "{} name must not be empty", kind),
            RightsError::DuplicateRole(name) => write!(f, "duplicate role '{}'", name),
            RightsError::DuplicateUser(name) => write!(f, "duplicate user '{}'", name),
            RightsError::UnknownRole(name) => write!(f, "unknown role '{}'", name),
            RightsError::UnknownUser(name) => write!(f, "unknown user '{}'", name),
            RightsError::InvalidRestriction(message) => {
                write!(f, "invalid row restriction: {}", message)
            }
        }
    }
}

impl std::error::Error for RightsError {}

/// Roles and users of an infobase, with case-insensitive name lookup.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RightsManager {
    /// Normalized name -> role.
    roles: BTreeMap<String, Role>,
    /// Normalized name -> user.
    users: BTreeMap<String, User>,
}

impl RightsManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds the rights model from a loaded configuration.
    ///
    /// * Roles are created for every role descriptor in `config.metadata_refs`
    ///   (class code 6) and for every [`super::RoleRights`] entry found in
    ///   `config.object_extras[*].rights`, even when no known right GUID is
    ///   present.
    /// * For each role entry on an object, known right GUIDs are mapped via
    ///   [`right_from_guid`] and granted on the object named by the
    ///   `object_extras` key. Unknown GUIDs are ignored.
    /// * Roles whose name is an administrator role («ПолныеПрава»,
    ///   «АдминистраторСистемы», «Администратор», case/space-insensitive)
    ///   receive the global [`Right::Administration`], which grants every
    ///   right on every object.
    /// * Row-level restrictions decoded from CONFIG role resources
    ///   (`object_extras[*].row_restrictions`, role name -> expressions) are
    ///   attached to the role for that object as raw expressions. Expressions
    ///   using `&Параметр` are parsed and resolved at evaluation time from
    ///   session parameters (missing parameters stay fail-closed); expressions
    ///   using 1C template scripts (`#Если ...`, `#Имя(...)`) are preserved
    ///   verbatim and [`CompiledRestriction::parse`] rejects them, so
    ///   evaluation stays fail-closed until they are expanded with
    ///   [`expand_rls_expression`] / [`CompiledRestriction::parse_with_context`].
    ///
    /// The configuration does not contain infobase users, so the returned
    /// manager has no users; register them with [`Self::add_user`] or
    /// [`Self::add_user_with_roles`] (or use
    /// [`Self::from_configuration_with_users`]).
    pub fn from_configuration(config: &Configuration) -> Self {
        let mut manager = RightsManager::new();
        for meta in &config.metadata_refs {
            if meta.kind_code == ROLE_METADATA_KIND_CODE && !meta.name.trim().is_empty() {
                manager.ensure_role(&meta.name);
            }
        }
        // `object_extras` is a HashMap: iterate objects in a stable order.
        let mut extras: Vec<(&String, &super::ObjectExtras)> =
            config.object_extras.iter().collect();
        extras.sort_by(|a, b| a.0.cmp(b.0));
        for (object_name, object_extras) in extras {
            for role_rights in &object_extras.rights {
                if role_rights.role_name.trim().is_empty() {
                    continue;
                }
                let role = manager.ensure_role(&role_rights.role_name);
                for guid in &role_rights.granted_rights {
                    if let Some(right) = right_from_guid(guid) {
                        role.grant_object(object_name.clone(), right);
                    }
                }
            }
            for (role_name, expressions) in &object_extras.row_restrictions {
                if role_name.trim().is_empty() || expressions.is_empty() {
                    continue;
                }
                let object_name = object_name.trim();
                if object_name.is_empty() {
                    continue;
                }
                let role = manager.ensure_role(role_name);
                let key = role
                    .restrictions
                    .keys()
                    .find(|k| k.eq_ignore_ascii_case(object_name))
                    .cloned()
                    .unwrap_or_else(|| object_name.to_string());
                let list = role.restrictions.entry(key).or_default();
                for expression in expressions {
                    let expression = expression.trim();
                    if expression.is_empty() {
                        continue;
                    }
                    if !list.iter().any(|existing| existing == expression) {
                        list.push(expression.to_string());
                    }
                }
            }
        }
        manager
    }

    /// Builds the rights model from `config` and registers `users` on it.
    /// Fails with the same errors as [`Self::add_user`] if a user has an empty
    /// or duplicate name or references an unknown role.
    pub fn from_configuration_with_users(
        config: &Configuration,
        users: impl IntoIterator<Item = User>,
    ) -> Result<Self, RightsError> {
        let mut manager = Self::from_configuration(config);
        for user in users {
            manager.add_user(user)?;
        }
        Ok(manager)
    }

    /// Returns the role with this name (case-insensitive), creating it when it
    /// does not exist yet. Administrator roles get global
    /// [`Right::Administration`] on creation.
    fn ensure_role(&mut self, name: &str) -> &mut Role {
        let name = name.trim();
        let key = name.to_lowercase();
        if !self.roles.contains_key(&key) {
            let mut role = Role::new(name);
            if is_admin_role_name(name) {
                role.grant(Right::Administration);
            }
            self.roles.insert(key.clone(), role);
        }
        self.roles
            .get_mut(&key)
            .expect("role was inserted above")
    }

    pub fn add_role(&mut self, role: Role) -> Result<(), RightsError> {
        if role.name.trim().is_empty() {
            return Err(RightsError::EmptyName("role"));
        }
        let key = role.name.to_lowercase();
        if self.roles.contains_key(&key) {
            return Err(RightsError::DuplicateRole(role.name));
        }
        self.roles.insert(key, role);
        Ok(())
    }

    pub fn remove_role(&mut self, name: &str) -> Option<Role> {
        self.roles.remove(&name.to_lowercase())
    }

    pub fn role(&self, name: &str) -> Option<&Role> {
        self.roles.get(&name.to_lowercase())
    }

    pub fn role_mut(&mut self, name: &str) -> Option<&mut Role> {
        self.roles.get_mut(&name.to_lowercase())
    }

    pub fn role_names(&self) -> Vec<&str> {
        self.roles.values().map(|r| r.name.as_str()).collect()
    }

    pub fn add_user(&mut self, user: User) -> Result<(), RightsError> {
        if user.name.trim().is_empty() {
            return Err(RightsError::EmptyName("user"));
        }
        let key = user.name.to_lowercase();
        if self.users.contains_key(&key) {
            return Err(RightsError::DuplicateUser(user.name));
        }
        for role in &user.roles {
            if self.role(role).is_none() {
                return Err(RightsError::UnknownRole(role.clone()));
            }
        }
        self.users.insert(key, user);
        Ok(())
    }

    /// Registers a user assigned to the given roles. Convenience wrapper around
    /// [`Self::add_user`] for callers that only have a user name and role
    /// names (for example after building roles from a configuration).
    pub fn add_user_with_roles<I, S>(
        &mut self,
        name: impl Into<String>,
        roles: I,
    ) -> Result<(), RightsError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut user = User::new(name);
        for role in roles {
            user.roles.push(role.as_ref().to_string());
        }
        self.add_user(user)
    }

    pub fn remove_user(&mut self, name: &str) -> Option<User> {
        self.users.remove(&name.to_lowercase())
    }

    pub fn user(&self, name: &str) -> Option<&User> {
        self.users.get(&name.to_lowercase())
    }

    pub fn user_mut(&mut self, name: &str) -> Option<&mut User> {
        self.users.get_mut(&name.to_lowercase())
    }

    pub fn user_names(&self) -> Vec<&str> {
        self.users.values().map(|u| u.name.as_str()).collect()
    }

    /// `true` when at least one user is registered.
    pub fn has_users(&self) -> bool {
        !self.users.is_empty()
    }

    /// Finds an existing, enabled user by name (case-insensitive) and returns
    /// the canonical user record. Disabled users and users with a password
    /// configured are not returned: use [`Self::authenticate_with_password`]
    /// for password-protected accounts.
    pub fn authenticate(&self, name: &str) -> Option<&User> {
        let user = self.user(name)?;
        if user.disabled || user.has_password() {
            None
        } else {
            Some(user)
        }
    }

    /// Sets (hashes) the password of an existing user; an empty password
    /// removes it.
    pub fn set_user_password(&mut self, name: &str, password: &str) -> Result<(), RightsError> {
        let user = self
            .user_mut(name)
            .ok_or_else(|| RightsError::UnknownUser(name.to_string()))?;
        user.set_password(password);
        Ok(())
    }

    /// Checks a user's password. Unknown or disabled users always fail; a user
    /// without a password accepts any (or empty) password.
    pub fn check_user_password(&self, name: &str, password: &str) -> bool {
        match self.user(name) {
            Some(user) if !user.disabled => user.check_password(password),
            _ => false,
        }
    }

    /// Authenticates a user with a password. Returns the canonical user
    /// record; `None` for unknown/disabled users or a wrong/missing password
    /// when the user has a password set.
    pub fn authenticate_with_password(&self, name: &str, password: &str) -> Option<&User> {
        let user = self.user(name)?;
        if user.disabled || !user.check_password(password) {
            return None;
        }
        Some(user)
    }

    /// `true` when the user exists, is enabled and has an administration role
    /// (global [`Right::Administration`] or an administrator role name).
    pub fn user_is_admin(&self, name: &str) -> bool {
        let Some(user) = self.user(name) else {
            return false;
        };
        if user.disabled {
            return false;
        }
        user.roles.iter().any(|role_name| {
            self.role(role_name)
                .map(|role| {
                    role.global.contains(&Right::Administration)
                        || is_admin_role_name(&role.name)
                })
                .unwrap_or(false)
        })
    }

    // ---- Row-level security ----------------------------------------------

    /// Adds/replaces the restriction expressions of `role` on `object`.
    /// Every expression is parsed first; an invalid expression leaves the
    /// existing restrictions unchanged.
    pub fn set_row_restrictions<I, S>(
        &mut self,
        role: &str,
        object: &str,
        expressions: I,
    ) -> Result<(), RightsError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let object = object.trim();
        if object.is_empty() {
            return Err(RightsError::EmptyName("object"));
        }
        let mut validated = Vec::new();
        for expression in expressions {
            let expression = expression.as_ref().trim();
            CompiledRestriction::parse(expression)
                .map_err(|e| RightsError::InvalidRestriction(format!("{}: {}", expression, e)))?;
            if !validated.iter().any(|e: &String| e == expression) {
                validated.push(expression.to_string());
            }
        }
        let role = self
            .role_mut(role)
            .ok_or_else(|| RightsError::UnknownRole(role.to_string()))?;
        let key = role
            .restrictions
            .keys()
            .find(|k| k.eq_ignore_ascii_case(object))
            .cloned()
            .unwrap_or_else(|| object.to_string());
        if validated.is_empty() {
            role.restrictions.remove(&key);
        } else {
            role.restrictions.insert(key, validated);
        }
        Ok(())
    }

    /// Replaces the row restriction of one role on one object with a single
    /// expression. An empty expression removes the restriction.
    pub fn set_row_restriction(
        &mut self,
        role: &str,
        object: &str,
        expression: &str,
    ) -> Result<(), RightsError> {
        if expression.trim().is_empty() {
            self.set_row_restrictions(role, object, std::iter::empty::<&str>())
        } else {
            self.set_row_restrictions(role, object, [expression])
        }
    }

    /// Appends one restriction expression to a role/object.
    pub fn add_row_restriction(
        &mut self,
        role: &str,
        object: &str,
        expression: &str,
    ) -> Result<(), RightsError> {
        let expression = expression.trim();
        CompiledRestriction::parse(expression)
            .map_err(|e| RightsError::InvalidRestriction(format!("{}: {}", expression, e)))?;
        let role = self
            .role_mut(role)
            .ok_or_else(|| RightsError::UnknownRole(role.to_string()))?;
        role.add_restriction(object, expression)
            .map_err(RightsError::InvalidRestriction)
    }

    /// Removes every restriction of `role` on `object`; `true` if any existed.
    pub fn remove_row_restrictions(&mut self, role: &str, object: &str) -> bool {
        let Some(role) = self.role_mut(role) else {
            return false;
        };
        let wanted = object.trim().to_lowercase();
        let key = role
            .restrictions
            .keys()
            .find(|k| k.trim().to_lowercase() == wanted)
            .cloned();
        match key {
            Some(key) => role.restrictions.remove(&key).is_some(),
            None => false,
        }
    }

    /// Restrictions of one role on `object` (before cross-role union).
    pub fn row_restrictions_for_role(&self, role: &str, object: &str) -> Vec<String> {
        self.role(role)
            .map(|role| role.row_restrictions(object))
            .unwrap_or_default()
    }

    /// Row-level restriction expressions that apply to `user` on `object`,
    /// united across all roles assigned to the user.
    ///
    /// * Unknown/disabled users and administrator roles («ПолныеПрава»,
    ///   «АдминистраторСистемы», «Администратор» or any role with global
    ///   [`Right::Administration`]) yield an empty list (no restrictions).
    /// * Duplicate expressions from several roles appear once.
    ///
    /// An empty result means "unrestricted"; callers that need fail-closed
    /// behaviour for unauthenticated sessions must check the session user
    /// separately ([`RightsManager::has_users`]).
    pub fn row_restrictions_for(&self, user: &str, object: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let Some(record) = self.user(user) else {
            return out;
        };
        if record.disabled || self.user_is_admin(user) {
            return out;
        }
        for role_name in &record.roles {
            let Some(role) = self.role(role_name) else {
                continue;
            };
            for expression in role.row_restrictions(object) {
                if !out.iter().any(|existing| existing == &expression) {
                    out.push(expression);
                }
            }
        }
        out
    }

    /// `true` when `user` has at least one row-level restriction on `object`.
    pub fn has_row_restrictions(&self, user: &str, object: &str) -> bool {
        !self.row_restrictions_for(user, object).is_empty()
    }

    /// `true` when any role in the manager defines a row-level restriction.
    pub fn has_any_restriction(&self) -> bool {
        self.roles.values().any(|role| role.has_restrictions())
    }

    /// All restrictions of all roles as flat records (for diagnostics/export).
    pub fn all_row_restrictions(&self) -> Vec<RowRestriction> {
        let mut out = Vec::new();
        for role in self.roles.values() {
            for (object, expressions) in &role.restrictions {
                for expression in expressions {
                    out.push(RowRestriction {
                        role: role.name.clone(),
                        object: object.clone(),
                        expression: expression.clone(),
                    });
                }
            }
        }
        out
    }

    /// Rights of a user on one object from every assigned role.
    pub fn effective_rights(&self, user: &str, object: &str) -> BTreeSet<Right> {
        let mut rights = BTreeSet::new();
        let Some(user) = self.user(user) else {
            return rights;
        };
        if user.disabled {
            return rights;
        }
        for role_name in &user.roles {
            let Some(role) = self.role(role_name) else {
                continue;
            };
            for right in Right::all() {
                if role.has_object_right(object, right) {
                    rights.insert(right);
                }
            }
        }
        rights
    }

    /// `true` when the user may perform `right` on `object`.
    pub fn has_right(&self, user: &str, object: &str, right: Right) -> bool {
        self.effective_rights(user, object).contains(&right)
    }

    /// Global rights (not tied to an object) of a user.
    pub fn global_rights(&self, user: &str) -> BTreeSet<Right> {
        let mut rights = BTreeSet::new();
        let Some(user) = self.user(user) else {
            return rights;
        };
        if user.disabled {
            return rights;
        }
        for role_name in &user.roles {
            if let Some(role) = self.role(role_name) {
                rights.extend(role.global.iter().copied());
            }
        }
        if rights.contains(&Right::Administration) {
            rights.extend(Right::all());
        }
        rights
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::{MetadataObject, MetadataRef, ObjectExtras, ObjectKind, RoleRights};
    use std::collections::HashMap;

    const RIGHT_UNKNOWN_DELETE: &str = "fb88c756-0000-0000-0000-000000000000";
    const RIGHT_UNKNOWN_OTHER: &str = "99999999-9999-9999-9999-999999999999";

    fn metadata_object(name: &str, kind: ObjectKind) -> MetadataObject {
        MetadataObject {
            name: name.into(),
            synonym: name.into(),
            kind,
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
            forms: Vec::new(),
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        }
    }

    fn role_rights(role_guid: &str, role_name: &str, granted: &[&str]) -> RoleRights {
        RoleRights {
            role_guid: role_guid.into(),
            role_name: role_name.into(),
            granted_rights: granted.iter().map(|g| (*g).to_string()).collect(),
        }
    }

    /// Synthetic configuration with three objects, several roles (including
    /// «ПолныеПрава») and unknown right GUIDs.
    fn configuration_with_roles() -> Configuration {
        let mut object_extras = HashMap::new();
        object_extras.insert(
            "Номенклатура".into(),
            ObjectExtras {
                rights: vec![
                    role_rights("r-read", "ЧтениеСправочников", &[RIGHT_GUID_READ]),
                    role_rights(
                        "r-store",
                        "Кладовщик",
                        &[
                            RIGHT_GUID_READ,
                            RIGHT_GUID_VIEW,
                            RIGHT_GUID_INSERT,
                            RIGHT_GUID_UPDATE,
                            RIGHT_UNKNOWN_DELETE,
                            RIGHT_UNKNOWN_OTHER,
                        ],
                    ),
                    role_rights(
                        "r-admin",
                        "ПолныеПрава",
                        &[RIGHT_GUID_READ, RIGHT_UNKNOWN_OTHER],
                    ),
                ],
                ..Default::default()
            },
        );
        object_extras.insert(
            "Заказы".into(),
            ObjectExtras {
                rights: vec![
                    role_rights(
                        "r-orders",
                        "МенеджерЗаказов",
                        &[RIGHT_GUID_READ, RIGHT_GUID_INSERT, RIGHT_GUID_UPDATE],
                    ),
                    role_rights("r-observer", "Наблюдатель", &[RIGHT_GUID_VIEW]),
                    role_rights(
                        "r-admin",
                        "ПолныеПрава",
                        &[RIGHT_GUID_READ, RIGHT_GUID_INSERT],
                    ),
                ],
                ..Default::default()
            },
        );
        object_extras.insert(
            "ОтчетПродаж".into(),
            ObjectExtras {
                rights: vec![
                    role_rights("r-read", "ЧтениеСправочников", &[RIGHT_GUID_READ]),
                    role_rights(
                        "r-unknown",
                        "ТолькоНеизвестное",
                        &[RIGHT_UNKNOWN_DELETE, RIGHT_UNKNOWN_OTHER],
                    ),
                ],
                ..Default::default()
            },
        );
        Configuration {
            name: "Тестовая".into(),
            synonym: "Тестовая".into(),
            version: "1.0".into(),
            object_tables: Vec::new(),
            objects: vec![
                metadata_object("Номенклатура", ObjectKind::Catalog),
                metadata_object("Заказы", ObjectKind::Document),
                metadata_object("ОтчетПродаж", ObjectKind::Report),
            ],
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: vec![
                MetadataRef {
                    guid: "role-admin-sys".into(),
                    kind_code: 6,
                    name: "АдминистраторСистемы".into(),
                    synonym: "Администратор системы".into(),
                },
                MetadataRef {
                    guid: "role-empty".into(),
                    kind_code: 6,
                    name: "ПустаяРоль".into(),
                    synonym: "Пустая роль".into(),
                },
            ],
            object_extras,
            common_modules: Vec::new(),
            templates: Vec::new(),
        }
    }

    fn manager() -> RightsManager {
        let mut manager = RightsManager::new();

        let mut reader = Role::new("Чтение");
        reader.grant_object("Номенклатура", Right::Read);

        let mut editor = Role::new("Редактирование");
        editor.grant_object("Номенклатура", Right::Update);
        editor.grant_object("Заказы", Right::Read);
        editor.grant_object("Заказы", Right::Post);

        manager.add_role(reader).unwrap();
        manager.add_role(editor).unwrap();
        manager
            .add_user(
                User::new("Иванов")
                    .with_full_name("Иванов Иван")
                    .with_role("Чтение")
                    .with_role("Редактирование"),
            )
            .unwrap();
        manager
            .add_user(User::new("Петров").with_role("Чтение"))
            .unwrap();
        manager
    }

    #[test]
    fn rights_are_united_across_roles() {
        let manager = manager();
        assert!(manager.has_right("Иванов", "Номенклатура", Right::Read));
        assert!(manager.has_right("Иванов", "Номенклатура", Right::Update));
        assert!(manager.has_right("Иванов", "Заказы", Right::Post));
        assert!(!manager.has_right("Иванов", "Заказы", Right::Delete));
        assert_eq!(
            manager.effective_rights("Иванов", "Номенклатура"),
            BTreeSet::from([Right::Read, Right::Update])
        );
    }

    #[test]
    fn names_are_case_insensitive() {
        let manager = manager();
        assert!(manager.role("редактирование").is_some());
        assert!(manager.user("иВаНоВ").is_some());
        assert!(manager.has_right("иванов", "номенклатура", Right::Read));
    }

    #[test]
    fn unknown_and_disabled_users_have_no_rights() {
        let mut manager = manager();
        assert!(manager.effective_rights("Нет", "Номенклатура").is_empty());
        assert!(!manager.has_right("Петров", "Номенклатура", Right::Update));

        manager.user_mut("Петров").unwrap().disabled = true;
        assert!(manager
            .effective_rights("Петров", "Номенклатура")
            .is_empty());
        assert!(manager.global_rights("Петров").is_empty());
    }

    #[test]
    fn administration_grants_everything() {
        let mut manager = RightsManager::new();
        let mut admin = Role::new("Полные права");
        admin.grant(Right::Administration);
        manager.add_role(admin).unwrap();
        manager
            .add_user(User::new("Администратор").with_role("Полные права"))
            .unwrap();

        for right in Right::all() {
            assert!(manager.has_right("Администратор", "ЛюбойОбъект", right));
        }
        assert!(manager
            .global_rights("Администратор")
            .contains(&Right::Administration));
    }

    #[test]
    fn roles_can_be_granted_revoked_and_validated() {
        let mut manager = manager();
        let role = manager.role_mut("Чтение").unwrap();
        role.grant_object("Справочник", Right::Insert);
        assert!(role.has_object_right("Справочник", Right::Insert));
        assert!(role.revoke_object("Справочник", Right::Insert));
        assert!(!role.revoke_object("Справочник", Right::Insert));
        assert!(!role.has_object_right("Справочник", Right::Insert));

        assert_eq!(
            manager.add_role(Role::new("чтение")),
            Err(RightsError::DuplicateRole("чтение".into()))
        );
        assert_eq!(
            manager.add_role(Role::new("  ")),
            Err(RightsError::EmptyName("role"))
        );
        assert_eq!(
            manager.add_user(User::new("Сидоров").with_role("Нет такой")),
            Err(RightsError::UnknownRole("Нет такой".into()))
        );
        assert_eq!(
            manager.add_user(User::new("Иванов")),
            Err(RightsError::DuplicateUser("Иванов".into()))
        );

        assert!(manager.remove_user("Петров").is_some());
        assert!(manager.remove_user("Петров").is_none());
        assert!(manager.remove_role("Чтение").is_some());
        assert_eq!(manager.role_names(), vec!["Редактирование"]);
        assert_eq!(manager.user_names(), vec!["Иванов"]);
    }

    #[test]
    fn right_from_guid_maps_only_verified_guids() {
        assert_eq!(right_from_guid(RIGHT_GUID_READ), Some(Right::Read));
        assert_eq!(
            right_from_guid(&RIGHT_GUID_VIEW.to_ascii_uppercase()),
            Some(Right::Read)
        );
        assert_eq!(
            right_from_guid(&format!("  {}  ", RIGHT_GUID_INSERT)),
            Some(Right::Insert)
        );
        assert_eq!(right_from_guid(RIGHT_GUID_UPDATE), Some(Right::Update));
        // Unverified GUIDs are ignored instead of being mapped to Delete/Post.
        assert_eq!(right_from_guid(RIGHT_UNKNOWN_DELETE), None);
        assert_eq!(right_from_guid(RIGHT_UNKNOWN_OTHER), None);
        assert_eq!(right_from_guid(""), None);
    }

    #[test]
    fn from_configuration_builds_roles_and_object_rights() {
        let manager = RightsManager::from_configuration(&configuration_with_roles());
        // The configuration carries no users.
        assert!(manager.user_names().is_empty());

        let names: BTreeSet<&str> = manager.role_names().into_iter().collect();
        assert_eq!(
            names,
            BTreeSet::from([
                "АдминистраторСистемы",
                "Кладовщик",
                "МенеджерЗаказов",
                "Наблюдатель",
                "ПолныеПрава",
                "ПустаяРоль",
                "ТолькоНеизвестное",
                "ЧтениеСправочников",
            ])
        );

        // Role from object_extras: Read on a catalog and on a report.
        let reader = manager.role("чтениесправочников").unwrap();
        assert_eq!(
            reader.objects.get("Номенклатура"),
            Some(&BTreeSet::from([Right::Read]))
        );
        assert_eq!(
            reader.objects.get("ОтчетПродаж"),
            Some(&BTreeSet::from([Right::Read]))
        );
        assert!(!reader.has_object_right("Заказы", Right::Read));
        assert!(!reader.global.contains(&Right::Administration));

        // Read/View/Insert/Update are mapped; the unknown GUIDs add nothing.
        let storekeeper = manager.role("Кладовщик").unwrap();
        assert_eq!(
            storekeeper.objects.get("Номенклатура"),
            Some(&BTreeSet::from([
                Right::Read,
                Right::Insert,
                Right::Update
            ]))
        );
        assert!(!storekeeper.has_object_right("Номенклатура", Right::Delete));
        assert!(!storekeeper.has_object_right("Номенклатура", Right::Post));
        assert!(!storekeeper.has_object_right("Номенклатура", Right::Administration));
        assert!(!storekeeper.has_object_right("Заказы", Right::Read));

        let orders = manager.role("МенеджерЗаказов").unwrap();
        assert_eq!(
            orders.objects.get("Заказы"),
            Some(&BTreeSet::from([
                Right::Read,
                Right::Insert,
                Right::Update
            ]))
        );

        // «Просмотр» maps conservatively to Read.
        let observer = manager.role("Наблюдатель").unwrap();
        assert_eq!(
            observer.objects.get("Заказы"),
            Some(&BTreeSet::from([Right::Read]))
        );
        assert!(!observer.has_object_right("Заказы", Right::Insert));

        // A role with only unknown right GUIDs exists but gets no rights.
        let unknown = manager.role("ТолькоНеизвестное").unwrap();
        assert!(unknown.objects.is_empty());
        assert!(unknown.global.is_empty());
        for right in Right::all() {
            assert!(!unknown.has_object_right("ОтчетПродаж", right));
        }

        // A role descriptor without object rights creates an empty role.
        let empty = manager.role("ПустаяРоль").unwrap();
        assert!(empty.objects.is_empty());
        assert!(empty.global.is_empty());

        // Administrator roles get global Administration -> every right.
        for name in ["ПолныеПрава", "АдминистраторСистемы"] {
            let admin = manager.role(name).unwrap();
            assert!(admin.global.contains(&Right::Administration), "{name}");
            for right in Right::all() {
                assert!(
                    admin.has_object_right("ЛюбойОбъект", right),
                    "{name} {right}"
                );
            }
        }
    }

    #[test]
    fn administrator_role_names_are_recognized() {
        let mut object_extras = HashMap::new();
        object_extras.insert(
            "Товары".into(),
            ObjectExtras {
                rights: vec![
                    role_rights("r1", "полные права", &[RIGHT_GUID_READ]),
                    role_rights("r2", "АДМИНИСТРАТОР", &[RIGHT_GUID_READ]),
                    role_rights("r3", "Администратор_Системы", &[RIGHT_GUID_READ]),
                    role_rights("r4", "АдминистраторСклада", &[RIGHT_GUID_READ]),
                ],
                ..Default::default()
            },
        );
        let config = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1.0".into(),
            object_tables: Vec::new(),
            objects: vec![metadata_object("Товары", ObjectKind::Catalog)],
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: Vec::new(),
            object_extras,
            common_modules: Vec::new(),
            templates: Vec::new(),
        };
        let manager = RightsManager::from_configuration(&config);
        for name in ["полные права", "АДМИНИСТРАТОР", "Администратор_Системы"] {
            let role = manager.role(name).unwrap();
            assert!(role.global.contains(&Right::Administration), "{name}");
            for right in Right::all() {
                assert!(
                    role.has_object_right("ПроизвольныйОбъект", right),
                    "{name} {right}"
                );
            }
        }
        let warehouse = manager.role("АдминистраторСклада").unwrap();
        assert!(!warehouse.global.contains(&Right::Administration));
        assert_eq!(
            warehouse.objects.get("Товары"),
            Some(&BTreeSet::from([Right::Read]))
        );
        assert!(!warehouse.has_object_right("Товары", Right::Insert));
    }

    #[test]
    fn configuration_roles_can_be_assigned_to_users() {
        let mut manager = RightsManager::from_configuration(&configuration_with_roles());

        // Unknown user has no rights before any registration.
        assert!(manager
            .effective_rights("Неизвестный", "Номенклатура")
            .is_empty());
        assert!(!manager.has_right("Неизвестный", "Номенклатура", Right::Read));
        assert!(manager.global_rights("Неизвестный").is_empty());

        manager
            .add_user_with_roles("Иванов", ["ЧтениеСправочников", "Кладовщик"])
            .unwrap();
        assert!(manager.has_right("Иванов", "Номенклатура", Right::Read));
        assert!(manager.has_right("Иванов", "Номенклатура", Right::Insert));
        assert!(manager.has_right("Иванов", "Номенклатура", Right::Update));
        assert!(!manager.has_right("Иванов", "Номенклатура", Right::Delete));
        assert!(!manager.has_right("Иванов", "Номенклатура", Right::Post));
        assert_eq!(
            manager.effective_rights("Иванов", "Номенклатура"),
            BTreeSet::from([Right::Read, Right::Insert, Right::Update])
        );
        assert!(manager.has_right("Иванов", "ОтчетПродаж", Right::Read));
        assert!(manager.effective_rights("Иванов", "Заказы").is_empty());
        assert!(!manager.global_rights("Иванов").contains(&Right::Administration));

        manager
            .add_user_with_roles("Администратор", ["ПолныеПрава"])
            .unwrap();
        for right in Right::all() {
            assert!(manager.has_right("Администратор", "ЛюбойОбъект", right));
        }
        assert_eq!(
            manager.global_rights("Администратор"),
            BTreeSet::from(Right::all())
        );

        // A user with only unknown GUID rights gets nothing.
        manager
            .add_user_with_roles("Петров", ["ТолькоНеизвестное"])
            .unwrap();
        for object in ["Номенклатура", "Заказы", "ОтчетПродаж"] {
            assert!(manager.effective_rights("Петров", object).is_empty());
        }
        assert!(manager.global_rights("Петров").is_empty());

        // Disabled users get nothing even with a real role.
        manager
            .add_user(User::new("Уволенный").with_role("Кладовщик").disabled())
            .unwrap();
        assert!(manager
            .effective_rights("Уволенный", "Номенклатура")
            .is_empty());

        // Validation errors are the same as for `add_user`.
        assert_eq!(
            manager.add_user_with_roles("Сидоров", ["Нет такой роли"]),
            Err(RightsError::UnknownRole("Нет такой роли".into()))
        );
        assert_eq!(
            manager.add_user_with_roles("Иванов", ["Кладовщик"]),
            Err(RightsError::DuplicateUser("Иванов".into()))
        );
    }

    #[test]
    fn from_configuration_with_users_registers_users_and_propagates_errors() {
        let config = configuration_with_roles();
        let manager = RightsManager::from_configuration_with_users(
            &config,
            [
                User::new("Иванов").with_role("Кладовщик"),
                User::new("Администратор").with_role("ПолныеПрава"),
            ],
        )
        .unwrap();
        assert_eq!(manager.user_names(), vec!["Администратор", "Иванов"]);
        assert!(manager.has_right("Иванов", "Номенклатура", Right::Update));
        assert!(manager.has_right("Администратор", "ОтчетПродаж", Right::Insert));
        assert!(manager.has_right(
            "Администратор",
            "ОтчетПродаж",
            Right::Administration
        ));

        let error = RightsManager::from_configuration_with_users(
            &config,
            [User::new("Плохой").with_role("Нет такой")],
        )
        .unwrap_err();
        assert_eq!(error, RightsError::UnknownRole("Нет такой".into()));
    }

    #[test]
    fn empty_configuration_builds_empty_manager() {
        let config = Configuration {
            name: "Пустая".into(),
            synonym: "Пустая".into(),
            version: "1.0".into(),
            object_tables: Vec::new(),
            objects: Vec::new(),
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: Vec::new(),
            object_extras: HashMap::new(),
            common_modules: Vec::new(),
            templates: Vec::new(),
        };
        let manager = RightsManager::from_configuration(&config);
        assert!(manager.role_names().is_empty());
        assert!(manager.user_names().is_empty());
        assert!(manager.effective_rights("Кто угодно", "Что угодно").is_empty());
    }

    #[test]
    fn right_parse_accepts_english_and_russian_aliases() {
        assert_eq!(Right::parse("Read"), Some(Right::Read));
        assert_eq!(Right::parse("  insert "), Some(Right::Insert));
        assert_eq!(Right::parse("UPDATE"), Some(Right::Update));
        assert_eq!(Right::parse("delete"), Some(Right::Delete));
        assert_eq!(Right::parse("Post"), Some(Right::Post));
        assert_eq!(Right::parse("administration"), Some(Right::Administration));
        assert_eq!(Right::parse("Чтение"), Some(Right::Read));
        assert_eq!(Right::parse("добавление"), Some(Right::Insert));
        assert_eq!(Right::parse("Изменение"), Some(Right::Update));
        assert_eq!(Right::parse("Удаление"), Some(Right::Delete));
        assert_eq!(Right::parse("Проведение"), Some(Right::Post));
        assert_eq!(Right::parse("Администрирование"), Some(Right::Administration));
        assert_eq!(Right::parse("unknown"), None);
        assert_eq!(Right::parse(""), None);
        for right in Right::all() {
            assert_eq!(Right::parse(right.as_str()), Some(right));
        }
    }

    #[test]
    fn right_to_guid_maps_only_verified_rights() {
        assert_eq!(right_to_guid(Right::Read), Some(RIGHT_GUID_READ));
        assert_eq!(right_to_guid(Right::Insert), Some(RIGHT_GUID_INSERT));
        assert_eq!(right_to_guid(Right::Update), Some(RIGHT_GUID_UPDATE));
        assert_eq!(right_to_guid(Right::Delete), None);
        assert_eq!(right_to_guid(Right::Post), None);
        assert_eq!(right_to_guid(Right::Administration), None);
    }

    #[test]
    fn admin_role_names_are_public() {
        assert!(is_admin_role_name("ПолныеПрава"));
        assert!(is_admin_role_name("полные права"));
        assert!(is_admin_role_name("Администратор_Системы"));
        assert!(!is_admin_role_name("АдминистраторСклада"));
    }

    #[test]
    fn has_users_and_authenticate_check_enabled_canonical_user() {
        let mut manager = RightsManager::new();
        assert!(!manager.has_users());
        let mut role = Role::new("Чтение");
        role.grant_object("Номенклатура", Right::Read);
        manager.add_role(role).unwrap();
        manager
            .add_user(User::new("Иванов").with_role("Чтение"))
            .unwrap();
        manager
            .add_user(User::new("Уволенный").with_role("Чтение").disabled())
            .unwrap();
        assert!(manager.has_users());

        let canonical = manager.authenticate("иВаНоВ").expect("enabled user");
        assert_eq!(canonical.name, "Иванов");
        assert!(manager.authenticate("нет такого").is_none());
        assert!(manager.authenticate("Уволенный").is_none());
        assert!(manager.authenticate("").is_none());
    }

    #[test]
    fn sha256_and_pbkdf2_match_known_vectors() {
        assert_eq!(
            hex_encode(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex_encode(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        // RFC 6070 PBKDF2-HMAC-SHA256 vector (c=1, dkLen=32).
        let dk = pbkdf2_hmac_sha256(b"password", b"salt", 1, 32);
        assert_eq!(
            hex_encode(&dk),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );
        // c=2 vector.
        assert_eq!(
            hex_encode(&pbkdf2_hmac_sha256(b"password", b"salt", 2, 32)),
            "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
        );
    }

    #[test]
    fn user_password_hash_is_salted_and_verifies() {
        let user = User::new("Иванов").with_password("секрет");
        assert!(user.has_password());
        assert_ne!(user.password_hash, "секрет");
        assert!(!user.password_hash.contains("секрет"));
        assert_eq!(user.password_hash.len(), 64);
        assert_eq!(user.password_salt.len(), 32);
        assert!(user.password_iterations >= 1);
        assert!(user.check_password("секрет"));
        assert!(!user.check_password("Секрет"));
        assert!(!user.check_password(""));
        assert!(!user.check_password("другой"));

        // Same password gets a different salt/hash.
        let other = User::new("Петров").with_password("секрет");
        assert_ne!(other.password_salt, user.password_salt);
        assert_ne!(other.password_hash, user.password_hash);

        // Empty password clears the protection: any password logs in.
        let mut cleared = user.clone();
        cleared.set_password("");
        assert!(!cleared.has_password());
        assert!(cleared.password_hash.is_empty());
        assert!(cleared.password_salt.is_empty());
        assert!(cleared.check_password(""));
        assert!(cleared.check_password("что угодно"));
    }

    #[test]
    fn manager_password_api_requires_matching_password() {
        let mut manager = manager();
        // Users without a password depend on nothing.
        assert!(manager.check_user_password("Петров", "любое"));
        assert!(manager.authenticate_with_password("петров", "любое").is_some());
        assert!(manager.authenticate("Петров").is_some());

        manager.set_user_password("Иванов", "пароль-1").unwrap();
        assert!(manager.user("Иванов").unwrap().has_password());
        assert!(manager.check_user_password("иванов", "пароль-1"));
        assert!(!manager.check_user_password("иванов", "пароль-2"));
        assert!(!manager.check_user_password("иванов", ""));
        assert_eq!(
            manager
                .authenticate_with_password("иВаНоВ", "пароль-1")
                .map(|u| u.name.clone()),
            Some("Иванов".to_string())
        );
        assert!(manager.authenticate_with_password("Иванов", "неверный").is_none());
        // Passwordless authenticate refuses users with a password.
        assert!(manager.authenticate("Иванов").is_none());
        // Unknown and disabled users fail even with an empty/no password.
        assert!(manager.authenticate_with_password("Нет такого", "x").is_none());
        assert!(!manager.check_user_password("Нет такого", "x"));
        manager.user_mut("Петров").unwrap().disabled = true;
        assert!(!manager.check_user_password("Петров", ""));
        assert!(manager.authenticate_with_password("Петров", "").is_none());
        assert_eq!(
            manager.set_user_password("Нет такого", "x"),
            Err(RightsError::UnknownUser("Нет такого".into()))
        );

        // Removing the password restores passwordless login.
        manager.set_user_password("Иванов", "").unwrap();
        assert!(!manager.user("Иванов").unwrap().has_password());
        assert!(manager.authenticate("Иванов").is_some());
        assert!(manager.authenticate_with_password("Иванов", "").is_some());
    }

    fn rls_fields(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_lowercase(), v.clone()))
            .collect()
    }

    #[test]
    fn rls_expression_language_and_fail_closed() {
        let row = rls_fields(&[
            ("Организация", Value::String("Фирма1".into())),
            ("Склад", Value::String("Основной".into())),
            ("Сумма", Value::Number(150.0)),
            ("Активен", Value::Bool(true)),
            ("Пометка", Value::Null),
        ]);
        assert!(row_matches_restriction("Организация = 'Фирма1'", &row));
        assert!(row_matches_restriction("организация = \"фирма1\"", &row));
        assert!(!row_matches_restriction("Организация = 'Фирма2'", &row));
        assert!(row_matches_restriction("Организация <> 'Фирма2'", &row));
        assert!(!row_matches_restriction("Организация <> 'Фирма1'", &row));
        assert!(row_matches_restriction("Организация = 'Фирма1' И Сумма > 100", &row));
        assert!(!row_matches_restriction("Организация = 'Фирма1' И Сумма > 200", &row));
        assert!(row_matches_restriction("Организация = 'Нет' ИЛИ Склад = 'Основной'", &row));
        assert!(row_matches_restriction("Склад В ('Розница', 'Основной')", &row));
        assert!(!row_matches_restriction("Склад В ('Розница', 'Опт')", &row));
        assert!(row_matches_restriction("Склад НЕ В ('Розница', 'Опт')", &row));
        assert!(row_matches_restriction("НЕ (Склад = 'Розница')", &row));
        assert!(row_matches_restriction("Сумма >= 150 И Сумма <= 150", &row));
        assert!(row_matches_restriction("Активен = Истина", &row));
        assert!(row_matches_restriction("Пометка ЕСТЬ NULL", &row));
        assert!(!row_matches_restriction("Склад ЕСТЬ NULL", &row));
        assert!(row_matches_restriction("Склад НЕ ЕСТЬ NULL", &row));
        // Dotted field names fall back to the last component.
        assert!(row_matches_restriction("Т.Организация = 'Фирма1'", &row));
        // Fail-closed: unknown field and unknown under NOT never allow a row.
        assert!(!row_matches_restriction("Неизвестное = 'x'", &row));
        assert!(!row_matches_restriction("НЕ (Неизвестное = 'x')", &row));
        assert!(!row_matches_restriction("Неизвестное <> 'x'", &row));
        assert!(!row_matches_restriction("Неизвестное ЕСТЬ NULL", &row));
        // NULL comparisons are unknown, not equal/unequal.
        assert!(!row_matches_restriction("Пометка = 'x'", &row));
        assert!(!row_matches_restriction("Пометка <> 'x'", &row));
        // Syntax errors are rejected by the parser.
        for bad in ["", "Организация", "Организация =", "Организация = 'x", "(Организация = 'a'", "Склад В ()"] {
            assert!(CompiledRestriction::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn rls_manager_api_combines_roles_and_ignores_admin() {
        let mut manager = RightsManager::new();
        let mut reader = Role::new("ЧтениеЗаказов");
        reader.grant_object("Заказы", Right::Read);
        let mut clerk = Role::new("Клерк");
        clerk.grant_object("Заказы", Right::Read);
        let mut admin_role = Role::new("ПолныеПрава");
        admin_role.grant(Right::Administration);
        let mut other = Role::new("Склад");
        other.grant_object("Товары", Right::Read);
        manager.add_role(reader).unwrap();
        manager.add_role(clerk).unwrap();
        manager.add_role(admin_role).unwrap();
        manager.add_role(other).unwrap();
        assert!(!manager.has_any_restriction());

        manager
            .set_row_restriction("ЧтениеЗаказов", "Заказы", "Организация = 'Фирма1'")
            .unwrap();
        manager
            .set_row_restriction("Клерк", "заказы", "Организация = 'Фирма2'")
            .unwrap();
        manager
            .add_row_restriction("Клерк", "Заказы", "Организация ==")
            .unwrap_err();
        assert!(manager.has_any_restriction());
        assert_eq!(
            manager.all_row_restrictions().len(),
            2,
            "{:?}",
            manager.all_row_restrictions()
        );

        manager
            .add_user(User::new("Иванов").with_role("ЧтениеЗаказов").with_role("Клерк"))
            .unwrap();
        manager
            .add_user(User::new("Петров").with_role("ЧтениеЗаказов"))
            .unwrap();
        manager
            .add_user(User::new("Админ").with_role("ПолныеПрава").with_role("ЧтениеЗаказов"))
            .unwrap();
        manager.add_user(User::new("Склад")).unwrap();

        // Union across roles.
        assert_eq!(
            manager.row_restrictions_for("Иванов", "ЗАКАЗЫ"),
            vec![
                "Организация = 'Фирма1'".to_string(),
                "Организация = 'Фирма2'".to_string()
            ]
        );
        assert_eq!(
            manager.row_restrictions_for("Петров", "Заказы"),
            vec!["Организация = 'Фирма1'".to_string()]
        );
        assert!(!manager.has_row_restrictions("Петров", "Товары"));
        // Admin role has no restrictions even when another role does.
        assert!(manager.row_restrictions_for("Админ", "Заказы").is_empty());
        // Unknown user / no matching role.
        assert!(manager.row_restrictions_for("Нет", "Заказы").is_empty());
        assert!(manager.row_restrictions_for("Склад", "Заказы").is_empty());

        // Invalid expression does not replace existing restrictions.
        assert!(matches!(
            manager.set_row_restriction("ЧтениеЗаказов", "Заказы", "Организация ="),
            Err(RightsError::InvalidRestriction(_))
        ));
        assert_eq!(
            manager.row_restrictions_for("Петров", "Заказы"),
            vec!["Организация = 'Фирма1'".to_string()]
        );
        assert!(matches!(
            manager.set_row_restriction("Нет роли", "Заказы", "Организация = 'x'"),
            Err(RightsError::UnknownRole(_))
        ));
        // Empty expression removes the restriction.
        manager
            .set_row_restriction("ЧтениеЗаказов", "Заказы", "")
            .unwrap();
        assert_eq!(
            manager.row_restrictions_for("Иванов", "Заказы"),
            vec!["Организация = 'Фирма2'".to_string()]
        );
        assert!(manager.remove_row_restrictions("Клерк", "Заказы"));
        assert!(!manager.has_any_restriction());
    }

    #[test]
    fn configuration_loads_role_row_restrictions_and_stays_fail_closed() {
        let mut config = configuration_with_roles();
        let orders = config.object_extras.get_mut("Заказы").expect("orders extras");
        orders.row_restrictions.insert(
            "МенеджерЗаказов".into(),
            vec![
                "ГДЕ Автор = &ТекущийПользователь".into(),
                "Организация = 'Фирма1'".into(),
            ],
        );
        orders.row_restrictions.insert(
            "Наблюдатель".into(),
            vec!["ГДЕ ЛОЖЬ".into(), "ГДЕ ЛОЖЬ".into(), "   ".into()],
        );

        let mut manager = RightsManager::from_configuration(&config);
        assert_eq!(
            manager.row_restrictions_for_role("МенеджерЗаказов", "Заказы"),
            vec![
                "ГДЕ Автор = &ТекущийПользователь".to_string(),
                "Организация = 'Фирма1'".to_string(),
            ]
        );
        // Empty/duplicate raw expressions are filtered out.
        assert_eq!(
            manager.row_restrictions_for_role("Наблюдатель", "ЗАКАЗЫ"),
            vec!["ГДЕ ЛОЖЬ".to_string()]
        );

        // Unsupported expressions are preserved verbatim (including `&`
        // session parameters and 1C template scripts) and never allow a row.
        let row = BTreeMap::new();
        assert!(!row_matches_restriction(
            "ГДЕ Автор = &ТекущийПользователь",
            &row
        ));
        assert!(!row_matches_restriction("ГДЕ ЛОЖЬ", &row));
        assert!(!row_matches_any_restriction(
            &manager.row_restrictions_for_role("Наблюдатель", "Заказы"),
            &row
        ));

        manager
            .add_user_with_roles("Петров", ["МенеджерЗаказов"])
            .unwrap();
        manager
            .add_user_with_roles("Сидоров", ["Наблюдатель"])
            .unwrap();
        assert_eq!(
            manager.row_restrictions_for("Петров", "ЗАКАЗЫ").len(),
            2
        );
        assert!(manager.has_row_restrictions("Сидоров", "Заказы"));
        // Valid expression still evaluates normally alongside raw ones.
        let mut fields = BTreeMap::new();
        fields.insert(
            "организация".to_string(),
            crate::core::Value::String("Фирма1".into()),
        );
        assert!(row_matches_any_restriction(
            &manager.row_restrictions_for("Петров", "Заказы"),
            &fields
        ));
    }

    #[test]
    fn rls_leading_gde_where_parentheses_params_and_literals() {
        let row = rls_fields(&[
            ("Автор", Value::String("Иванов".into())),
            ("Склад", Value::String("Основной".into())),
            ("Дата", Value::Date("02.01.2024 00:00:00".into())),
            ("Активен", Value::Bool(true)),
        ]);
        let mut params = BTreeMap::new();
        params.insert(
            "ТекущийПользователь".to_string(),
            Value::String("Иванов".into()),
        );
        params.insert("Флаг".to_string(), Value::Bool(true));
        params.insert(
            "Список".to_string(),
            Value::Array(vec![
                Value::String("Розница".into()),
                Value::String("Основной".into()),
            ]),
        );
        let mut structure = BTreeMap::new();
        structure.insert("Автор".to_string(), Value::String("Иванов".into()));
        params.insert("Объект".to_string(), Value::Structure(structure));

        // Optional leading ГДЕ/WHERE and parenthesised wrappers.
        assert!(CompiledRestriction::parse("ГДЕ Автор = &ТекущийПользователь").is_ok());
        assert!(row_matches_restriction_with_params(
            "ГДЕ Автор = &ТекущийПользователь",
            &row,
            &params
        ));
        assert!(row_matches_restriction_with_params(
            "WHERE Автор = &ТекущийПользователь",
            &row,
            &params
        ));
        assert!(row_matches_restriction_with_params(
            "(ГДЕ Автор = &ТекущийПользователь)",
            &row,
            &params
        ));
        // Parameters on either side, case-insensitive lookup, dotted parameter
        // fields and boolean parameters used as predicates.
        assert!(row_matches_restriction_with_params(
            "(&ТекущийПользователь = Автор)",
            &row,
            &params
        ));
        assert!(row_matches_restriction_with_params(
            "ГДЕ Автор = &ОБЪЕКТ.Автор",
            &row,
            &params
        ));
        assert!(row_matches_restriction_with_params("ГДЕ &Флаг", &row, &params));
        assert!(!row_matches_restriction_with_params(
            "ГДЕ НЕ &Флаг",
            &row,
            &params
        ));
        let mut lower_params = BTreeMap::new();
        lower_params.insert(
            "текущийпользователь".to_string(),
            Value::String("Иванов".into()),
        );
        assert!(row_matches_restriction_with_params(
            "ГДЕ Автор = &ТЕКУЩИЙПОЛЬЗОВАТЕЛЬ",
            &row,
            &lower_params
        ));
        // Array parameters in IN and date literals.
        assert!(row_matches_restriction_with_params(
            "Склад В (&Список)",
            &row,
            &params
        ));
        assert!(row_matches_restriction_with_params(
            "Дата = ДатаВремя(2024, 1, 2)",
            &row,
            &params
        ));
        // Boolean constants after leading ГДЕ.
        assert!(!row_matches_restriction("ГДЕ ЛОЖЬ", &row));
        assert!(row_matches_restriction("ГДЕ ИСТИНА", &row));
        // Missing parameters are unknown and never allow a row, even negated.
        assert!(!row_matches_restriction_with_params(
            "ГДЕ Автор = &Нет",
            &row,
            &params
        ));
        assert!(!row_matches_restriction_with_params(
            "ГДЕ Автор <> &Нет",
            &row,
            &params
        ));
        assert!(!row_matches_restriction_with_params(
            "ГДЕ НЕ (Автор = &Нет)",
            &row,
            &params
        ));
        assert!(!row_matches_restriction_with_params(
            "ГДЕ &Нет",
            &row,
            &params
        ));
        assert!(!row_matches_restriction_with_params(
            "Склад В (&Нет)",
            &row,
            &params
        ));
        assert!(!row_matches_restriction_with_params(
            "Склад НЕ В (&Нет)",
            &row,
            &params
        ));
        assert!(!row_matches_restriction(
            "ГДЕ Автор = &ТекущийПользователь",
            &row
        ));
        // Doubled quote escaping inside string literals still works.
        let mut quotes_row = rls_fields(&[("Имя", Value::String("О'Нил".into()))]);
        assert!(row_matches_restriction(
            "Имя = 'О''Нил'",
            &quotes_row
        ));
        quotes_row.insert("имя".into(), Value::String("a\"b".into()));
        assert!(row_matches_restriction("Имя = \"a\"\"b\"", &quotes_row));
    }

    #[test]
    fn rls_template_expansion_and_preprocessor_fail_closed() {
        let row = rls_fields(&[("Автор", Value::String("Иванов".into()))]);
        let mut params = BTreeMap::new();
        params.insert(
            "ТекущийПользователь".to_string(),
            Value::String("Иванов".into()),
        );
        params.insert("Флаг".to_string(), Value::Bool(true));
        params.insert("Список".to_string(), Value::String(";Тест;".into()));
        let templates = vec![
            RlsTemplate::from_signature(
                "ДляОбъекта(ПолеОбъекта)",
                "ГДЕ #ПолеОбъекта = &ТекущийПользователь",
            ),
            RlsTemplate::from_signature(
                "ПоЗначениям",
                "#Если \"#Параметр(1)\" = \"x\" #Тогда ГДЕ Автор = \"#Параметр(2)\" #Иначе ГДЕ ЛОЖЬ #КонецЕсли",
            ),
            RlsTemplate::from_signature("Плохой", "ГДЕ #Неизвестное = 'x'"),
        ];

        // Named template parameter substitution.
        let compiled =
            CompiledRestriction::parse_with_context("#ДляОбъекта(\"Автор\")", &params, &templates)
                .unwrap();
        assert!(compiled.matches_with_params(&row, &params));
        assert!(row_matches_restriction_with_context(
            "#ДляОбъекта(\"Автор\")",
            &row,
            &params,
            &templates
        ));
        // Missing session parameter inside the predicate stays fail-closed.
        let empty = BTreeMap::new();
        assert!(!row_matches_restriction_with_context(
            "#ДляОбъекта(\"Автор\")",
            &row,
            &empty,
            &templates
        ));

        // Preprocessor condition selects the branch; missing condition param
        // makes the script unparseable (fail-closed).
        let script =
            "#Если &Флаг #Тогда #ДляОбъекта(\"Автор\") #Иначе ГДЕ ЛОЖЬ #КонецЕсли";
        assert!(row_matches_restriction_with_context(
            script,
            &row,
            &params,
            &templates
        ));
        let mut false_params = params.clone();
        false_params.insert("Флаг".to_string(), Value::Bool(false));
        assert!(!row_matches_restriction_with_context(
            script,
            &row,
            &false_params,
            &templates
        ));
        assert!(
            CompiledRestriction::parse_with_context(script, &empty, &templates).is_err()
        );
        assert!(!row_matches_restriction_with_context(
            script,
            &row,
            &empty,
            &templates
        ));

        // #ИначеЕсли + СтрСодержит + nested blocks.
        let elseif = "#Если &Нет #Тогда ГДЕ ЛОЖЬ #ИначеЕсли СтрСодержит(&Список, \";Тест;\") #Тогда #Если &Флаг #Тогда #ДляОбъекта(\"Автор\") #Иначе ГДЕ ЛОЖЬ #КонецЕсли #Иначе ГДЕ ЛОЖЬ #КонецЕсли";
        let mut if_params = params.clone();
        if_params.insert("Нет".to_string(), Value::Bool(false));
        assert!(row_matches_restriction_with_context(
            elseif,
            &row,
            &if_params,
            &templates
        ));

        // Positional #Параметр(n) arguments.
        assert!(row_matches_restriction_with_context(
            "#ПоЗначениям(\"x\", \"Иванов\")",
            &row,
            &params,
            &templates
        ));
        assert!(!row_matches_restriction_with_context(
            "#ПоЗначениям(\"y\", \"Иванов\")",
            &row,
            &params,
            &templates
        ));

        // Unknown templates, unresolved placeholders and malformed scripts are
        // errors and never allow a row.
        assert!(CompiledRestriction::parse_with_context(
            "#Неизвестный(\"x\")",
            &params,
            &templates
        )
        .is_err());
        assert!(!row_matches_restriction_with_context(
            "#Неизвестный(\"x\")",
            &row,
            &params,
            &templates
        ));
        assert!(CompiledRestriction::parse("#Неизвестный(\"x\")").is_err());
        assert!(
            CompiledRestriction::parse_with_context("#Плохой()", &params, &templates).is_err()
        );
        assert!(!row_matches_restriction_with_context(
            "#Плохой()",
            &row,
            &params,
            &templates
        ));
        assert!(CompiledRestriction::parse_with_context(
            "#Если &Флаг #Тогда ГДЕ ЛОЖЬ",
            &params,
            &templates
        )
        .is_err());
        // Confidence check: unknown template call fails closed even with all
        // params present, while an unselected unknown branch is ignored.
        let branch = "#Если &Флаг #Тогда ГДЕ Автор = \"Иванов\" #Иначе #Неизвестный() #КонецЕсли";
        assert!(row_matches_restriction_with_context(
            branch,
            &row,
            &params,
            &templates
        ));

        // Decoded RoleRlsTemplate converts directly.
        let role_template = crate::meta::config_headers::RoleRlsTemplate {
            signature: "X(A)".into(),
            name: "X".into(),
            params: vec!["A".into()],
            body: "ГДЕ #A = 'v'".into(),
        };
        let converted: RlsTemplate = (&role_template).into();
        assert_eq!(converted.name, "X");
        assert!(CompiledRestriction::parse_with_context(
            "#X(\"Поле\")",
            &params,
            std::slice::from_ref(&converted)
        )
        .is_ok());
    }

    #[test]
    fn rls_observed_template_kinds_placeholders_and_context() {
        let row = rls_fields(&[
            ("Автор", Value::String("Иванов".into())),
            ("Code", Value::String("001".into())),
            ("Организация", Value::String("Фирма1".into())),
        ]);
        let mut params = BTreeMap::new();
        params.insert("Флаг".to_string(), Value::Bool(true));
        params.insert(
            "ТекущийПользователь".to_string(),
            Value::String("Иванов".into()),
        );
        params.insert(
            "Списки".to_string(),
            Value::String("|Документ.Заказ:Контрагент;".into()),
        );
        params.insert("Поле".to_string(), Value::String("001".into()));
        let templates = vec![
            RlsTemplate::from_signature(
                "ДляОбъекта(ПолеОбъекта)",
                "#Если &Флаг #Тогда ГДЕ #ПолеОбъекта = &ТекущийПользователь #Иначе ГДЕ ЛОЖЬ #КонецЕсли",
            ),
            RlsTemplate::from_signature(
                "ДляРегистра(Регистр,Поле1,Поле2,Поле3,Поле4,Поле5)",
                "#Если #ИмяТекущегоПраваДоступа <> \"Чтение\" #Тогда ГДЕ ИСТИНА #ИначеЕсли СтрСодержит(&Списки, #ИмяТекущейТаблицы + \":#Поле1;\") #Тогда ГДЕ Code = &Поле #Иначе ГДЕ ЛОЖЬ #КонецЕсли",
            ),
            RlsTemplate::from_signature(
                "ПоЗначениям()",
                "#Если \"#Параметр(2)\" = \"Чтение\" И &Флаг #Тогда ГДЕ #ИмяТекущейТаблицы = \"Справочник.Товары\" И Организация = \"#Параметр(3)\" #Иначе ГДЕ ЛОЖЬ #КонецЕсли",
            ),
            RlsTemplate::from_signature(
                "Обертка()",
                "#Если &Флаг #Тогда #Шаблон(\"ДляОбъекта\", \"Автор\") #Иначе ГДЕ ЛОЖЬ #КонецЕсли",
            ),
            RlsTemplate::from_signature(
                "ПроверкаВида()",
                "#Если &Внешний = Значение(Справочник.ВнешниеПользователи.ПустаяСсылка) #Тогда ГДЕ ЛОЖЬ #Иначе ГДЕ Code = '001' #КонецЕсли",
            ),
        ];
        let object_context = RlsExpansionContext::with_table_name("Справочник.Товары");

        // ДляОбъекта with named parameter and #Если.
        let direct = CompiledRestriction::parse_with_context_names(
            "#ДляОбъекта(\"Автор\")",
            &params,
            &templates,
            &object_context,
        )
        .unwrap();
        assert!(direct.matches_with_params(&row, &params));

        // ДляРегистра uses #ИмяТекущейТаблицы / #ИмяТекущегоПраваДоступа in a
        // preprocessor condition with string concatenation; context table is
        // passed in and the right defaults to Чтение.
        let registry = CompiledRestriction::parse_with_context_names(
            "#ДляРегистра(\"Регистр\", \"Контрагент\", \"\", \"\", \"\", \"\")",
            &params,
            &templates,
            &RlsExpansionContext::with_table_name("Документ.Заказ"),
        )
        .unwrap();
        assert!(registry.matches_with_params(&row, &params));
        // Without a table name the built-in placeholder stays unresolved and
        // the script fails closed instead of allowing the row.
        assert!(CompiledRestriction::parse_with_context(
            "#ДляРегистра(\"Регистр\", \"Контрагент\", \"\", \"\", \"\", \"\")",
            &params,
            &templates,
        )
        .is_err());

        // ПоЗначениям positional #Параметр(n) and built-in table placeholder.
        let values = CompiledRestriction::parse_with_context_names(
            "#ПоЗначениям(\"Справочник.Товары\", \"Чтение\", \"Фирма1\")",
            &params,
            &templates,
            &object_context,
        )
        .unwrap();
        assert!(values.matches_with_params(&row, &params));
        let wrong = CompiledRestriction::parse_with_context_names(
            "#ПоЗначениям(\"Справочник.Товары\", \"Чтение\", \"Фирма2\")",
            &params,
            &templates,
            &object_context,
        )
        .unwrap();
        assert!(!wrong.matches_with_params(&row, &params));

        // Nested templates via #Шаблон("Имя", args).
        let nested = CompiledRestriction::parse_with_context_names(
            "#Обертка()",
            &params,
            &templates,
            &object_context,
        )
        .unwrap();
        assert!(nested.matches_with_params(&row, &params));
        let mut flag_off = params.clone();
        flag_off.insert("Флаг".to_string(), Value::Bool(false));
        let nested_off = CompiledRestriction::parse_with_context_names(
            "#Обертка()",
            &flag_off,
            &templates,
            &object_context,
        )
        .unwrap();
        assert!(!nested_off.matches_with_params(&row, &flag_off));

        // Значение(Справочник.X.ПустаяСсылка) resolves empty refs.
        let empty_ref = Value::Ref(crate::core::value::Ref::new("ВнешниеПользователи", ""));
        let mut ref_params = params.clone();
        ref_params.insert("Внешний".to_string(), empty_ref);
        let ref_check = CompiledRestriction::parse_with_context(
            "#ПроверкаВида()",
            &ref_params,
            &templates,
        )
        .unwrap();
        assert!(!ref_check.matches_with_params(&row, &ref_params));
        // Missing Значение() parameter is fail-closed.
        assert!(
            CompiledRestriction::parse_with_context("#ПроверкаВида()", &params, &templates)
                .is_err()
        );

        // Positional parameter zero is rejected.
        let zero_template = RlsTemplate::from_signature("Zero()", "ГДЕ #Параметр(0) = 'x'");
        assert!(CompiledRestriction::parse_with_context(
            "#Zero()",
            &params,
            std::slice::from_ref(&zero_template)
        )
        .is_err());
    }

    #[test]
    fn rls_script_like_templates_stay_fail_closed() {
        let row = rls_fields(&[("Code", Value::String("001".into()))]);
        let mut params = BTreeMap::new();
        params.insert("Флаг".to_string(), Value::Bool(true));
        let templates = vec![
            RlsTemplate::from_signature(
                "Запрос",
                "ВЫБРАТЬ ПЕРВЫЕ 1 ИСТИНА ИЗ РегистрСведений.КлючиДоступа КАК К",
            ),
            RlsTemplate::from_signature("ОшибкаШаблона", "Ошибка: обновите шаблон"),
            RlsTemplate::from_signature(
                "ВеткаОшибки",
                "#Если &Флаг #Тогда Ошибка: нет прав #Иначе ГДЕ Code = '001' #КонецЕсли",
            ),
            RlsTemplate::from_signature("НеизвестныйВызов", "#НетТакогоШаблона(\"x\")"),
        ];
        for call in [
            "#Запрос()",
            "#ОшибкаШаблона()",
            "#ВеткаОшибки()",
            "#НеизвестныйВызов()",
        ] {
            assert!(
                !row_matches_restriction_with_context(call, &row, &params, &templates),
                "{call}"
            );
            assert!(CompiledRestriction::parse_with_context(call, &params, &templates).is_err());
        }
        // Unselected error branch is ignored, selected safe branch still works.
        let branch = "#Если &Флаг #Тогда ГДЕ Code = '001' #Иначе Ошибка: нет прав #КонецЕсли";
        assert!(row_matches_restriction_with_context(
            branch, &row, &params, &templates
        ));
        let mut off = params.clone();
        off.insert("Флаг".to_string(), Value::Bool(false));
        assert!(!row_matches_restriction_with_context(
            branch, &row, &off, &templates
        ));
    }

    #[test]
    fn role_resources_extract_templates_and_drop_conflicting_definitions() {
        use crate::meta::loader::parse_v8_json;
        let doc_guid = "10000000-0000-0000-0000-000000000004";
        let right_read = "20000000-0000-0000-0000-000000000001";
        let rights_group = "30000000-0000-0000-0000-000000000001";
        let rls_read = "1c87578f-9e09-4ec0-a991-5629c87b1588";
        let role_a = "40000000-0000-0000-0000-000000000001";
        let role_b = "40000000-0000-0000-0000-000000000002";
        let role_c = "40000000-0000-0000-0000-000000000003";
        let rights_json = |doc_templates: &str| {
            format!(
                r#"{{10,{{1,{{{{1,{doc_guid},0,0}},{{1,2,{rights_group},1,{right_read},1,1,{{{rls_read},{{1,{{1,"ГДЕ Code = '001'",0}}}}}}}}}}}},{{{doc_templates}}},4294967295,1,0,4294967295}}"#
            )
        };
        let resource_a = parse_v8_json(&rights_json(
            r##"2,{"ДляОбъекта(ПолеОбъекта)","ГДЕ #ПолеОбъекта = 'x'"},{"ПоЗначениям()","#Если &Флаг #Тогда ГДЕ ИСТИНА #КонецЕсли"}"##,
        ))
        .unwrap();
        let resource_b = parse_v8_json(&rights_json(
            r##"1,{"ДляОбъекта(ПолеОбъекта)","ГДЕ #ПолеОбъекта = 'x'"}"##,
        ))
        .unwrap();
        // Same-named template with a different body -> ambiguous, omitted.
        let resource_c = parse_v8_json(&rights_json(
            r##"1,{"ПоЗначениям()","ГДЕ ЛОЖЬ"}"##,
        ))
        .unwrap();
        let templates = super::rls_templates_from_role_resources(vec![
            (format!("{role_a}.0"), resource_a),
            (format!("{role_b}.0"), resource_b),
            (format!("{role_c}.0"), resource_c),
        ]);
        // ДляОбъекта (identical in two roles) is kept once; ПоЗначениям is
        // ambiguous and dropped (fail-closed).
        assert_eq!(templates.len(), 1);
        assert_eq!(templates[0].name, "ДляОбъекта");
        assert_eq!(templates[0].params, vec!["ПолеОбъекта".to_string()]);
        assert!(templates.iter().all(|t| t.name != "ПоЗначениям"));

        let mut params = BTreeMap::new();
        params.insert("Флаг".to_string(), Value::Bool(true));
        let row = rls_fields(&[("Code", Value::String("001".into()))]);
        // Ambiguous template is not registered -> fail-closed.
        assert!(CompiledRestriction::parse_with_context(
            "#ПоЗначениям()",
            &params,
            &templates
        )
        .is_err());
        // Present template expands.
        assert!(CompiledRestriction::parse_with_context(
            "#ДляОбъекта(\"Code\")",
            &params,
            &templates
        )
        .is_ok());

        // Raw CONFIG entries: decode only role GUIDs listed in the config.
        let json_a = rights_json(
            r##"1,{"ДляОбъекта(ПолеОбъекта)","ГДЕ #ПолеОбъекта = 'x'"}"##,
        );
        let mut raw = vec![0xEF, 0xBB, 0xBF];
        raw.extend_from_slice(json_a.as_bytes());
        let entries = vec![
            crate::storage::dt::DtEntry {
                name: format!("{role_a}.0"),
                data: raw.clone(),
            },
            crate::storage::dt::DtEntry {
                name: "99999999-9999-9999-9999-999999999999.0".into(),
                data: raw,
            },
        ];
        let from_entries =
            super::rls_templates_from_config_entries(&entries, &[role_a.to_string()]);
        assert_eq!(from_entries.len(), 1);
        assert_eq!(from_entries[0].name, "ДляОбъекта");
        // Unknown/empty role GUID lists are ignored.
        assert!(super::rls_templates_from_config_entries(&entries, &[]).is_empty());
        let _ = row;
    }

    /// Guarded real-base check (W26-4 / W25-B). Run with
    /// `REMOVE1C_REAL_BASE_TEST=1` and optionally `REMOVE1C_REAL_BASE=<1Cv8.1CD>`.
    /// Loads CONFIG read-only, decodes role templates/restrictions and reports
    /// how many restrictions are parseable before/after template wiring.
    #[test]
    fn real_base_rls_template_wiring_guarded() {
        if std::env::var("REMOVE1C_REAL_BASE_TEST").as_deref() != Ok("1") {
            return;
        }
        let path = std::env::var("REMOVE1C_REAL_BASE").unwrap_or_else(|_| {
            r"C:\Users\victor\Documents\AccBase\1Cv8.1CD".to_string()
        });
        let file = crate::storage::Cd1File::open(std::path::Path::new(&path)).unwrap();
        let config = crate::meta::loader::load_configuration(&file).unwrap();
        let entries = crate::meta::loader::load_config_entries(&file).unwrap();
        let role_guids = super::role_guids_from_configuration(&config);
        let templates = super::rls_templates_from_config_entries(&entries, &role_guids);
        let mut rows: Vec<(String, String)> = Vec::new();
        let mut unique: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for (object, extras) in &config.object_extras {
            for expressions in extras.row_restrictions.values() {
                for expression in expressions {
                    rows.push((object.clone(), expression.clone()));
                    unique.insert(expression.clone());
                }
            }
        }
        let count_parsed = |params: &BTreeMap<String, Value>, tpls: &[super::RlsTemplate]| -> usize {
            rows.iter()
                .filter(|(object, expression)| {
                    let context = super::RlsExpansionContext::with_table_name(object);
                    super::CompiledRestriction::parse_with_context_names(
                        expression, params, tpls, &context,
                    )
                    .is_ok()
                })
                .count()
        };
        let empty = BTreeMap::new();
        let before = count_parsed(&empty, &[]);
        let after = count_parsed(&empty, &templates);
        let mut scenario = BTreeMap::new();
        scenario.insert(
            "ограничениедоступанауровнезаписейуниверсально".to_string(),
            Value::Bool(false),
        );
        scenario.insert(
            "ограничениедоступанауровнезаписейвключено".to_string(),
            Value::Bool(false),
        );
        let before_scenario = count_parsed(&scenario, &[]);
        let after_scenario = count_parsed(&scenario, &templates);
        eprintln!(
            "REAL_RLS roles={} templates={} rows={} unique={} empty_params: {} -> {} ; scenario_params: {} -> {}",
            role_guids.len(),
            templates.len(),
            rows.len(),
            unique.len(),
            before,
            after,
            before_scenario,
            after_scenario
        );
        assert!(after >= before);
        assert!(after_scenario >= before_scenario);
    }
}
