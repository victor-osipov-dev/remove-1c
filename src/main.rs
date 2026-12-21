// Headless HTTP server of remove-1c (Rust implementation).
// Contract: GET /state, GET /action?op=...&text=...&path=...
// State lives in api::Session (core::Db + forms runtime); GUI lives in
// src/bin/gui.rs (egui); /shot is not implemented headless (501).
// Optional env REMOVE1C_BASE=<path to 1Cv8.1CD>: load catalogs/documents from
// the real infobase via core::persist::load_from_cd1 and use that Db snapshot
// for every fresh enterprise.open; otherwise sessions use demo_configuration.
use remove_1c::api::{self, ApplyMode, Session};
use remove_1c::apply_config::ApplyReport;
use remove_1c::core::Db;
use remove_1c::designer::{ConfigDiff, DiffEntry, Project};
use remove_1c::jesc;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                let h = (b[i + 1] as char).to_digit(16);
                let l = (b[i + 2] as char).to_digit(16);
                if let (Some(h), Some(l)) = (h, l) {
                    out.push((h * 16 + l) as u8);
                    i += 3;
                } else {
                    out.push(b[i]);
                    i += 1;
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_get(q: &str, key: &str) -> String {
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return pct_decode(v);
            }
        }
    }
    String::new()
}

/// Position of the blank line separating HTTP headers from the body.
fn header_end(data: &[u8]) -> Option<usize> {
    data.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .or_else(|| data.windows(2).position(|w| w == b"\n\n").map(|p| p + 1))
}

/// Value of the `Content-Length` header, if present.
fn content_length(head: &str) -> usize {
    for line in head.lines() {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                return value.trim().parse().unwrap_or(0);
            }
        }
    }
    0
}

/// Read one HTTP request (headers plus the announced body).
fn read_request(stream: &mut TcpStream) -> String {
    let mut data: Vec<u8> = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => data.extend_from_slice(&buf[..n]),
            Err(_) => break,
        }
        if let Some(end) = header_end(&data) {
            let head = String::from_utf8_lossy(&data[..end]);
            let body_start = if data.get(end..end + 2) == Some(b"\r\n") {
                end + 4
            } else {
                end + 2
            };
            if data.len() >= body_start + content_length(&head) {
                break;
            }
        } else if data.len() > (1 << 20) {
            break;
        }
    }
    String::from_utf8_lossy(&data).into_owned()
}

/// Minimal reader for a JSON string member (`{"key": "value"}`).
///
/// The headless server has no JSON dependency; this understands escapes
/// (`\"`, `\\`, `\/`, `\n`, `\r`, `\t` and `\uXXXX`) which is enough for the
/// `{"project": "<path>"}` bodies of the designer endpoints.
fn json_string(body: &str, key: &str) -> Option<String> {
    let needle = format!("\"{}\"", key);
    let start = body.find(&needle)? + needle.len();
    let rest = &body[start..];
    let colon = rest.find(':')?;
    let rest = rest[colon + 1..].trim_start();
    let mut chars = rest.strip_prefix('"')?.chars();
    let mut out = String::new();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    if let Some(ch) = u32::from_str_radix(&hex, 16)
                        .ok()
                        .and_then(char::from_u32)
                    {
                        out.push(ch);
                    }
                }
                other => out.push(other),
            },
            other => out.push(other),
        }
    }
    None
}

fn json_error(message: &str) -> String {
    format!("{{\"ok\":false,\"error\":{}}}", jesc(message))
}

/// JSON report of an applied configuration (names plus `[name, rows]` pairs of
/// the migration plan). A merged apply also reports `keptObjects`; a full
/// synchronization keeps the original shape.
fn report_json(report: &ApplyReport, mode: ApplyMode) -> String {
    fn names(items: &[String]) -> String {
        items
            .iter()
            .map(|s| jesc(s))
            .collect::<Vec<_>>()
            .join(",")
    }
    fn pairs(items: &[(String, usize)]) -> String {
        items
            .iter()
            .map(|(name, rows)| format!("[{},{}]", jesc(name), rows))
            .collect::<Vec<_>>()
            .join(",")
    }
    fn attrs(items: &[(String, String)]) -> String {
        items
            .iter()
            .map(|(object, attr)| format!("[{},{}]", jesc(object), jesc(attr)))
            .collect::<Vec<_>>()
            .join(",")
    }
    let kept = if mode.is_merge() {
        format!(",\"keptObjects\":{}", report.kept_objects)
    } else {
        String::new()
    };
    format!(
        "{{\"ok\":true,\"applied\":true,\"addedObjects\":[{}],\"removedObjects\":[{}],\"changedObjects\":[{}],\"changedAttributes\":[{}],\"droppedPostingRules\":{}{}}}",
        names(&report.migration.added_objects),
        pairs(&report.migration.removed_objects),
        names(&report.changed_objects),
        attrs(&report.changed_attributes),
        report.migration.dropped_posting_rules,
        kept
    )
}

/// JSON preview of a configuration apply: the diff summary, one array per
/// change class and whether applying it would lose stored data.
fn preview_json(diff: &ConfigDiff, db: &Db) -> String {
    fn names(entries: &[DiffEntry]) -> String {
        entries
            .iter()
            .map(|e| jesc(&e.object))
            .collect::<Vec<_>>()
            .join(",")
    }
    fn attrs(entries: &[DiffEntry]) -> String {
        entries
            .iter()
            .map(|e| {
                format!(
                    "[{},{}]",
                    jesc(&e.object),
                    jesc(e.attribute.as_deref().unwrap_or(""))
                )
            })
            .collect::<Vec<_>>()
            .join(",")
    }
    format!(
        "{{\"ok\":true,\"summary\":{},\"addedObjects\":[{}],\"removedObjects\":[{}],\"changedObjects\":[{}],\"addedAttributes\":[{}],\"removedAttributes\":[{}],\"changedAttributes\":[{}],\"droppedPostingRules\":{},\"destructive\":{}}}",
        jesc(&diff.summary()),
        names(&diff.added_objects),
        names(&diff.removed_objects),
        names(&diff.changed_objects),
        attrs(&diff.added_attributes),
        attrs(&diff.removed_attributes),
        attrs(&diff.changed_attributes),
        diff.dropped_posting_rules,
        diff.has_destructive_changes(db)
    )
}

fn respond(stream: &mut TcpStream, code: u16, body: &str) {
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        code,
        if code == 200 { "OK" } else { "Error" },
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body.as_bytes());
    let _ = stream.flush();
}

/// Session over the server's base snapshot (or the demo), remembering the
/// base file so configuration export/save and write-back can use it.
fn base_session(base: &Option<Db>, base_source: &Option<PathBuf>) -> Session {
    let mut session = match base {
        Some(db) => Session::with_db(db.clone()),
        None => Session::new(),
    };
    if let Some(source) = base_source {
        session.set_source_base(source.clone());
    }
    session
}

fn handle(
    mut stream: TcpStream,
    app: &Mutex<Option<Session>>,
    base: &Option<Db>,
    base_source: &Option<PathBuf>,
) {
    let req = read_request(&mut stream);
    let (head, body) = match req.split_once("\r\n\r\n") {
        Some((head, body)) => (head, body),
        None => match req.split_once("\n\n") {
            Some((head, body)) => (head, body),
            None => (req.as_str(), ""),
        },
    };
    let first = head.lines().next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("");
    let url = parts.next().unwrap_or("/");
    let (path, query) = match url.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (url.to_string(), String::new()),
    };
    match path.as_str() {
        "/state" => {
            let a = app.lock().unwrap();
            respond(&mut stream, 200, &api::state_json(a.as_ref()));
        }
        "/action" => {
            let op = query_get(&query, "op");
            let text = query_get(&query, "text");
            let p = query_get(&query, "path");
            let mut a = app.lock().unwrap();
            let (ok, detail) = if op == "enterprise.open" {
                // Reset to a fresh session over the same base snapshot (or demo).
                *a = Some(base_session(base, base_source));
                (true, "enterprise-opened".to_string())
            } else {
                match a.as_mut() {
                    Some(session) => session.apply_op(&op, &text, &p),
                    None => (false, "no enterprise window".to_string()),
                }
            };
            let body = format!(
                "{{\"ok\":{},\"op\":{},\"detail\":{}}}",
                ok,
                jesc(&op),
                jesc(&detail)
            );
            respond(&mut stream, 200, &body);
        }
        "/designer/apply/preview" => {
            if method != "POST" {
                respond(
                    &mut stream,
                    405,
                    "{\"ok\":false,\"error\":\"use POST /designer/apply/preview\"}",
                );
                return;
            }
            let Some(project_path) = json_string(body, "project") else {
                respond(
                    &mut stream,
                    400,
                    &json_error("expected a JSON body {\"project\": \"<path>\"}"),
                );
                return;
            };
            let mode = match ApplyMode::parse(json_string(body, "mode").as_deref()) {
                Ok(mode) => mode,
                Err(e) => {
                    respond(&mut stream, 400, &json_error(&e));
                    return;
                }
            };
            let project = match Project::open(&project_path) {
                Ok(project) => project,
                Err(e) => {
                    respond(&mut stream, 400, &json_error(&e.to_string()));
                    return;
                }
            };
            let mut guard = app.lock().unwrap();
            if guard.is_none() {
                *guard = Some(base_session(base, base_source));
            }
            let session = guard.as_mut().unwrap();
            match session.preview_configuration_apply(&project.model, mode) {
                Ok(diff) => respond(&mut stream, 200, &preview_json(&diff, &session.db)),
                Err(e) => respond(&mut stream, 200, &json_error(&e)),
            }
        }
        "/designer/apply" => {
            if method != "POST" {
                respond(
                    &mut stream,
                    405,
                    "{\"ok\":false,\"error\":\"use POST /designer/apply\"}",
                );
                return;
            }
            let Some(project_path) = json_string(body, "project") else {
                respond(
                    &mut stream,
                    400,
                    &json_error("expected a JSON body {\"project\": \"<path>\"}"),
                );
                return;
            };
            let mode = match ApplyMode::parse(json_string(body, "mode").as_deref()) {
                Ok(mode) => mode,
                Err(e) => {
                    respond(&mut stream, 400, &json_error(&e));
                    return;
                }
            };
            let project = match Project::open(&project_path) {
                Ok(project) => project,
                Err(e) => {
                    respond(&mut stream, 400, &json_error(&e.to_string()));
                    return;
                }
            };
            let mut guard = app.lock().unwrap();
            if guard.is_none() {
                // No enterprise session yet: apply to a fresh one (the base
                // snapshot when REMOVE1C_BASE is set, otherwise the demo).
                *guard = Some(base_session(base, base_source));
            }
            let session = guard.as_mut().unwrap();
            let result = match mode {
                ApplyMode::Full => session
                    .apply_configuration(&project.model)
                    .map_err(|e| e.to_string()),
                ApplyMode::Merge => session.apply_configuration_merged(&project.model),
            };
            match result {
                Ok(report) => respond(&mut stream, 200, &report_json(&report, mode)),
                Err(e) => respond(&mut stream, 200, &json_error(&e)),
            }
        }
        "/designer/config/export" => {
            if method != "POST" {
                respond(
                    &mut stream,
                    405,
                    "{\"ok\":false,\"error\":\"use POST /designer/config/export\"}",
                );
                return;
            }
            let mut guard = app.lock().unwrap();
            if guard.is_none() {
                *guard = Some(base_session(base, base_source));
            }
            let session = guard.as_mut().unwrap();
            // A session created from the base snapshot (or by /designer/launch)
            // may not know the source file yet; the server's base is it.
            if session.source_base().is_none() {
                if let Some(source) = base_source {
                    session.set_source_base(source.clone());
                }
            }
            match session.configuration_bundle() {
                Ok(bundle) => respond(
                    &mut stream,
                    200,
                    &format!("{{\"ok\":true,\"bundle\":{}}}", jesc(&bundle)),
                ),
                Err(e) => respond(&mut stream, 400, &json_error(&e)),
            }
        }
        "/designer/config/save" => {
            if method != "POST" {
                respond(
                    &mut stream,
                    405,
                    "{\"ok\":false,\"error\":\"use POST /designer/config/save\"}",
                );
                return;
            }
            let expected =
                "expected a JSON body {\"path\": \"<target>\", \"bundle\": \"<text>\"}";
            let (Some(target), Some(bundle)) =
                (json_string(body, "path"), json_string(body, "bundle"))
            else {
                respond(&mut stream, 400, &json_error(expected));
                return;
            };
            let mut guard = app.lock().unwrap();
            if guard.is_none() {
                *guard = Some(base_session(base, base_source));
            }
            let session = guard.as_mut().unwrap();
            if session.source_base().is_none() {
                if let Some(source) = base_source {
                    session.set_source_base(source.clone());
                }
            }
            match session.save_configuration_bundle(Path::new(&target), &bundle) {
                Ok(()) => respond(&mut stream, 200, "{\"ok\":true}"),
                Err(e) => respond(&mut stream, 400, &json_error(&e)),
            }
        }
        "/designer/launch" => {
            if method != "POST" {
                respond(
                    &mut stream,
                    405,
                    "{\"ok\":false,\"error\":\"use POST /designer/launch\"}",
                );
                return;
            }
            let Some(project_path) = json_string(body, "project") else {
                respond(
                    &mut stream,
                    400,
                    &json_error("expected a JSON body {\"project\": \"<path>\"}"),
                );
                return;
            };
            let project = match Project::open(&project_path) {
                Ok(project) => project,
                Err(e) => {
                    respond(&mut stream, 400, &json_error(&e.to_string()));
                    return;
                }
            };
            match Session::from_model(&project.model) {
                Ok(session) => {
                    let state = session.state_json();
                    *app.lock().unwrap() = Some(session);
                    respond(&mut stream, 200, &state);
                }
                Err(e) => respond(&mut stream, 200, &json_error(&e.to_string())),
            }
        }
        "/shot" => {
            respond(
                &mut stream,
                501,
                "{\"ok\":false,\"error\":\"headless server: use the egui GUI binary for screenshots\"}",
            );
        }
        _ => respond(&mut stream, 404, "{\"ok\":false,\"error\":\"not found\"}"),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut port: u16 = 8792;
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--port" && i + 1 < args.len() {
            port = args[i + 1].parse().unwrap_or(port);
            i += 2;
        } else {
            i += 1;
        }
    }

    // Optional real base snapshot for REMOVE1C_BASE; fall back to demo on error.
    // The source file is kept next to the snapshot so sessions can export and
    // write back the configuration.
    let (base, base_source): (Option<Db>, Option<PathBuf>) =
        match std::env::var("REMOVE1C_BASE") {
            Ok(p) if !p.trim().is_empty() => match Session::open_base(Path::new(p.trim())) {
                Ok(session) => {
                    eprintln!("loaded base {} ({} catalogs, {} documents)", p.trim(), session.db.catalogs.len(), session.db.documents.len());
                    let source = session.source_base().map(|s| s.to_path_buf());
                    (Some(session.db), source)
                }
                Err(e) => {
                    eprintln!("warning: failed to load REMOVE1C_BASE={}: {}; using demo", p, e);
                    (None, None)
                }
            },
            _ => (None, None),
        };

    let listener = TcpListener::bind(("127.0.0.1", port)).expect("bind failed");
    eprintln!("1c-clone-rust (headless) listening on 127.0.0.1:{}", port);
    let app: Mutex<Option<Session>> = Mutex::new(None);
    for stream in listener.incoming() {
        if let Ok(s) = stream {
            handle(s, &app, &base, &base_source);
        }
    }
}
