//! Per-user favorites and history of the data-driven enterprise shell,
//! persisted in the base's work directory between runs.
//!
//! File layout (`enterprise_state.txt` in `work_dir_for(base)`):
//!
//! ```text
//! remove1c-enterprise-state 1
//! <user>\tF\tS\t<id>\t<title>
//! <user>\tF\tI\t<name>\t<title>\t<kind>\t<opt-section-id>\t<opt-section-title>
//! <user>\tH\t...
//! ```
//!
//! Fields are tab-separated and backslash-escaped (`\\`, `\t`, `\n`, `\r`);
//! `F` is «Избранное», `H` is «История». An option field is `0` for `None`
//! or `1` followed by the escaped value for `Some`. Every user has their own
//! favorites and history, as in 1C:Enterprise.
use super::enterprise_shell::{EntItem, EntItemKind, EntPlace, HISTORY_LIMIT};
use super::*;
use std::collections::BTreeMap;

pub(super) const ENT_STATE_HEADER: &str = "remove1c-enterprise-state 1";
const ENT_STATE_FILE: &str = "enterprise_state.txt";

/// Favorites and history of one enterprise user.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct EntUserPlaces {
    pub favorites: Vec<EntPlace>,
    pub history: Vec<EntPlace>,
}

/// File inside a base's work directory that keeps enterprise places.
pub(super) fn enterprise_state_file(work_dir: &Path) -> PathBuf {
    work_dir.join(ENT_STATE_FILE)
}

fn escape_field(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(c),
        }
    }
    out
}

fn unescape_field(s: &str) -> Option<String> {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            '\\' => out.push('\\'),
            't' => out.push('\t'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            _ => return None,
        }
    }
    Some(out)
}

fn encode_opt(value: Option<&str>) -> String {
    match value {
        None => "0".to_string(),
        Some(v) => format!("1{}", escape_field(v)),
    }
}

/// `None` for an invalid field, otherwise the decoded option.
fn decode_opt(field: &str) -> Option<Option<String>> {
    match field.as_bytes().first() {
        Some(b'0') if field.len() == 1 => Some(None),
        Some(b'1') => unescape_field(&field[1..]).map(Some),
        _ => None,
    }
}

fn encode_place_line(user: &str, list: char, place: &EntPlace) -> String {
    let mut fields: Vec<String> = vec![escape_field(user), list.to_string()];
    match place {
        EntPlace::Section { id, title } => {
            fields.push("S".into());
            fields.push(escape_field(id));
            fields.push(escape_field(title));
        }
        EntPlace::Item {
            item,
            section_id,
            section_title,
        } => {
            fields.push("I".into());
            fields.push(escape_field(&item.name));
            fields.push(escape_field(&item.title));
            fields.push(item.kind.code().into());
            fields.push(encode_opt(section_id.as_deref()));
            fields.push(encode_opt(section_title.as_deref()));
        }
    }
    fields.join("\t")
}

fn decode_place(fields: &[&str]) -> Option<EntPlace> {
    match fields.first().copied()? {
        "S" if fields.len() == 3 => Some(EntPlace::Section {
            id: unescape_field(fields[1])?,
            title: unescape_field(fields[2])?,
        }),
        "I" if fields.len() == 6 => Some(EntPlace::Item {
            item: EntItem {
                name: unescape_field(fields[1])?,
                title: unescape_field(fields[2])?,
                kind: EntItemKind::from_code(fields[3])?,
            },
            section_id: decode_opt(fields[4])?,
            section_title: decode_opt(fields[5])?,
        }),
        _ => None,
    }
}

/// Serialize every user's favorites and history. Users are written in name
/// order so the file is deterministic.
pub(super) fn encode_enterprise_state(map: &BTreeMap<String, EntUserPlaces>) -> String {
    let mut out = String::new();
    out.push_str(ENT_STATE_HEADER);
    out.push('\n');
    for (user, places) in map {
        for place in &places.favorites {
            out.push_str(&encode_place_line(user, 'F', place));
            out.push('\n');
        }
        for place in &places.history {
            out.push_str(&encode_place_line(user, 'H', place));
            out.push('\n');
        }
    }
    out
}

/// Parse the state file. A missing/foreign header yields no data; malformed
/// lines are skipped so one damaged record does not discard the others.
/// Duplicate favorites/history entries collapse and history is capped.
pub(super) fn parse_enterprise_state(text: &str) -> BTreeMap<String, EntUserPlaces> {
    let mut out: BTreeMap<String, EntUserPlaces> = BTreeMap::new();
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines();
    match lines.next().map(str::trim) {
        Some(first) if first == ENT_STATE_HEADER => {}
        _ => return out,
    }
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() < 3 {
            continue;
        }
        let Some(user) = unescape_field(fields[0]) else {
            continue;
        };
        if user.is_empty() {
            continue;
        }
        let list = fields[1];
        if list != "F" && list != "H" {
            continue;
        }
        let Some(place) = decode_place(&fields[2..]) else {
            continue;
        };
        let entry = out.entry(user).or_default();
        if list == "F" {
            if !entry.favorites.contains(&place) {
                entry.favorites.push(place);
            }
        } else if !entry.history.contains(&place) {
            entry.history.push(place);
            entry.history.truncate(HISTORY_LIMIT);
        }
    }
    out
}

fn read_state_file(path: &Path) -> BTreeMap<String, EntUserPlaces> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse_enterprise_state(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
        Err(e) => {
            eprintln!(
                "warning: failed to read enterprise state {}: {}",
                path.display(),
                e
            );
            BTreeMap::new()
        }
    }
}

/// Write through a temporary file in the same directory, falling back to a
/// direct write if an atomic rename is not possible.
fn write_state_file(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            eprintln!(
                "warning: failed to create enterprise state directory {}: {}",
                parent.display(),
                e
            );
            return;
        }
    }
    let tmp = path.with_extension("tmp");
    if let Err(e) = std::fs::write(&tmp, text.as_bytes()) {
        eprintln!(
            "warning: failed to write enterprise state {}: {}",
            tmp.display(),
            e
        );
        return;
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        if let Err(e2) = std::fs::write(path, text.as_bytes()) {
            eprintln!(
                "warning: failed to save enterprise state {}: {} (rename: {})",
                path.display(),
                e2,
                e
            );
        }
        let _ = std::fs::remove_file(&tmp);
    }
}

impl App {
    /// Log in a shell user: apply the session context and restore the user's
    /// remembered favorites and history.
    pub(super) fn ent_login_user(&mut self, user: &str) {
        let canonical = self
            .session
            .current_user()
            .map(str::to_string)
            .unwrap_or_else(|| user.to_string());
        self.set_ent_session_date(&canonical);
        self.load_enterprise_places(&canonical);
    }

    /// Replace the current shell user's favorites/history with the saved state
    /// for `user` (empty when the user has no saved places yet).
    pub(super) fn load_enterprise_places(&mut self, user: &str) {
        let Some(path) = self.enterprise_state_path.as_deref() else {
            return;
        };
        let saved = read_state_file(path)
            .remove(user)
            .unwrap_or_default();
        if let Some(shell) = self.enterprise_shell.as_mut() {
            shell.favorites = saved.favorites;
            shell.history = saved.history;
        }
    }

    /// Persist the logged-in user's favorites and history, keeping the other
    /// users' records in the same file intact.
    pub(super) fn save_enterprise_places(&self) {
        let Some(path) = self.enterprise_state_path.as_deref() else {
            return;
        };
        let Some(shell) = self.enterprise_shell.as_ref() else {
            return;
        };
        let Some(user) = shell.user.as_deref() else {
            return;
        };
        let mut map = read_state_file(path);
        if shell.favorites.is_empty() && shell.history.is_empty() {
            map.remove(user);
        } else {
            map.insert(
                user.to_string(),
                EntUserPlaces {
                    favorites: shell.favorites.clone(),
                    history: shell.history.clone(),
                },
            );
        }
        write_state_file(path, &encode_enterprise_state(&map));
    }
}
