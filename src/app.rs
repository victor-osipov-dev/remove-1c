// Shared state/logic for the 1C clone (Rust rewrite).
// Used by both the headless HTTP server (src/main.rs) and the egui GUI (src/bin/gui.rs).
// Behaviour mirrors the C# clone (Enterprise.cs) measured against the live original.
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Default)]
pub struct Line {
    pub nom: String,
    pub price: f64,
    pub qty: f64,
    pub discount: f64,
    pub sum: f64,
}

#[derive(Clone)]
pub struct DocRow {
    pub date: String,
    pub number: String,
    pub posted: bool,
    pub lines: Vec<Line>,
}

#[derive(Clone, Default)]
pub struct DocEdit {
    pub number: String,
    pub date: String,
    pub posted: bool,
    pub written: bool,
    pub lines: Vec<Line>,
    pub row_index: Option<usize>,
}

#[derive(Clone)]
pub struct Ent {
    pub kind: String, // "", catalogList, docList, docItem, catalogItem
    pub title: String,
    pub sel_tab: i32, // 0=Главное, 1=Основная (measured live in original)
    pub sections: Vec<String>,
    pub doc_rows: Vec<DocRow>,
    pub edit: DocEdit,
    pub next_number: u64,
}

impl Default for Ent {
    fn default() -> Self {
        Ent {
            kind: String::new(),
            title: String::new(),
            sel_tab: 0,
            sections: [
                "Номенклатура",
                "Заказы",
                "Журналы документов",
                "Перечисления",
                "Отчеты",
                "РасчетСтоимостиЗаказа",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            doc_rows: Vec::new(),
            edit: DocEdit::default(),
            next_number: 1,
        }
    }
}

impl Ent {
    pub fn open_section(&mut self, path: &str) {
        self.sel_tab = 1;
        self.kind = if path == "Заказы" {
            "docList".into()
        } else {
            "catalogList".into()
        };
        self.title = path.to_string();
    }

    pub fn create_doc(&mut self) {
        self.kind = "docItem".into();
        self.edit = DocEdit {
            date: now_date(),
            ..Default::default()
        };
    }

    pub fn add_line(&mut self) {
        self.edit.lines.push(Line::default());
    }

    pub fn set_line(&mut self, idx: usize, field: &str, val: &str) {
        if idx >= self.edit.lines.len() {
            self.edit.lines.push(Line::default());
        }
        let l = &mut self.edit.lines[idx];
        match field {
            "nom" => l.nom = val.to_string(),
            "price" => l.price = parse_num(val),
            "qty" => l.qty = parse_num(val),
            "discount" => l.discount = parse_num(val),
            "sum" => l.sum = parse_num(val),
            _ => {}
        }
    }

    pub fn commit(&mut self, close: bool, post: bool) {
        if self.edit.number.is_empty() {
            self.edit.number = format!("{:08}", self.next_number);
            self.next_number += 1;
        }
        self.edit.written = true;
        self.edit.posted = post;
        let row = DocRow {
            date: self.edit.date.clone(),
            number: self.edit.number.clone(),
            posted: post,
            lines: self.edit.lines.clone(),
        };
        match self.edit.row_index {
            Some(idx) if idx < self.doc_rows.len() => self.doc_rows[idx] = row,
            _ => self.doc_rows.push(row),
        }
        if close {
            self.kind = "docList".into();
            self.title = "Заказы".into();
        }
    }

    pub fn post_from_list(&mut self) {
        if !self.doc_rows.is_empty() {
            let last = self.doc_rows.len() - 1;
            self.doc_rows[last].posted = true;
        }
    }

    pub fn open_doc(&mut self, idx: usize) -> bool {
        if idx < self.doc_rows.len() {
            let r = self.doc_rows[idx].clone();
            self.edit = DocEdit {
                number: r.number.clone(),
                date: r.date.clone(),
                posted: r.posted,
                written: true,
                lines: r.lines.clone(),
                row_index: Some(idx),
            };
            self.kind = "docItem".into();
            self.title = "Заказы".into();
            true
        } else {
            false
        }
    }

    pub fn form_title(&self) -> String {
        if self.kind == "docItem" {
            if self.edit.number.is_empty() {
                let mut t = "Заказы (создание)".to_string();
                if !self.edit.lines.is_empty() {
                    t.push_str(" *");
                }
                t
            } else {
                format!("Заказы {} от {}", self.edit.number, self.edit.date)
            }
        } else {
            self.title.clone()
        }
    }
}

pub fn jesc(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

pub fn num(v: f64) -> String {
    if v == v.trunc() && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        let s = format!("{:.2}", v);
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// C# FmtMoney port: "0.00" with trailing zeros trimmed but at least one decimal kept (100 -> "100,0").
pub fn fmt_money(v: f64) -> String {
    let mut s = format!("{:.2}", v).replace('.', ",");
    while s.ends_with('0') {
        let comma = s.find(',').unwrap_or(usize::MAX);
        if comma < s.len() - 2 {
            s.pop();
        } else {
            break;
        }
    }
    s
}

/// C# FmtNum port: integers plain, else up to 2 decimals trimmed.
pub fn fmt_num(v: f64) -> String {
    if v == v.trunc() && v.abs() < 1e15 {
        return format!("{}", v as i64);
    }
    let mut s = format!("{:.2}", v).replace('.', ",");
    while s.ends_with('0') {
        s.pop();
    }
    if s.ends_with(',') {
        s.pop();
    }
    s
}

pub fn parse_num(s: &str) -> f64 {
    s.trim().replace(',', ".").parse().unwrap_or(0.0)
}

// UTC+3 (host TZ) civil date from unix seconds, format dd.MM.yyyy H:mm:ss.
pub fn now_date() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
        + 3 * 3600;
    let days = secs.div_euclid(86400);
    let tod = secs.rem_euclid(86400);
    let (h, mi, sec) = (tod / 3600, (tod % 3600) / 60, tod % 60);
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{:02}.{:02}.{} {:02}:{:02}:{:02}", d, m, y, h, mi, sec)
}

pub fn state_json(ent: Option<&Ent>) -> String {
    let mut s = String::from("{\"ok\":true,\"app\":\"1c-clone-rust\",\"mode\":\"headless-skeleton\",");
    match ent {
        None => s.push_str("\"enterprise\":null}"),
        Some(e) => {
            s.push_str("\"enterprise\":{\"form\":{");
            s.push_str(&format!(
                "\"kind\":{},\"title\":{},",
                jesc(&e.kind),
                jesc(&e.form_title())
            ));
            if e.kind == "docItem" {
                s.push_str(&format!(
                    "\"number\":{},\"date\":{},\"posted\":{},\"written\":{},\"tabular\":\"Товары\",\"columns\":[\"N\",\"Номенклатура\",\"Цена\",\"Количество\",\"Скидка\",\"Сумма\"],\"lines\":[",
                    jesc(&e.edit.number),
                    jesc(&e.edit.date),
                    e.edit.posted,
                    e.edit.written
                ));
                for (i, l) in e.edit.lines.iter().enumerate() {
                    if i > 0 {
                        s.push(',');
                    }
                    s.push_str(&format!(
                        "{{\"nom\":{},\"price\":{},\"qty\":{},\"discount\":{},\"sum\":{}}}",
                        jesc(&l.nom),
                        num(l.price),
                        num(l.qty),
                        num(l.discount),
                        num(l.sum)
                    ));
                }
                s.push_str("],\"modeled\":true");
            } else if e.kind == "docList" {
                s.push_str("\"rows\":[");
                for (i, r) in e.doc_rows.iter().enumerate() {
                    if i > 0 {
                        s.push(',');
                    }
                    let sel = !e.doc_rows.is_empty() && i == e.doc_rows.len() - 1;
                    s.push_str(&format!(
                        "{{\"date\":{},\"number\":{},\"posted\":{},\"selected\":{}}}",
                        jesc(&r.date),
                        jesc(&r.number),
                        r.posted,
                        sel
                    ));
                }
                s.push_str("],\"modeled\":true");
            } else {
                s.push_str("\"rows\":[],\"modeled\":true");
            }
            s.push_str(&format!("}},\"selTab\":{},\"sections\":[", e.sel_tab));
            for (i, sec) in e.sections.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                s.push_str(&jesc(sec));
            }
            s.push_str("],\"modeled\":true}");
            s.push('}');
        }
    }
    s
}

fn need<'a>(ent: &'a mut Option<Ent>) -> Result<&'a mut Ent, (bool, String)> {
    match ent {
        Some(e) => Ok(e),
        None => Err((false, "no enterprise window".into())),
    }
}

/// Returns (ok, detail). `ent` is the optional enterprise state.
pub fn apply_op(ent: &mut Option<Ent>, op: &str, text: &str, path: &str) -> (bool, String) {
    match op {
        "enterprise.open" => {
            *ent = Some(Ent::default());
            (true, "enterprise-opened".into())
        }
        "enterprise.openSection" => match need(ent) {
            Ok(e) => {
                e.open_section(path);
                (true, format!("form {} {}", e.kind, path))
            }
            Err(r) => r,
        },
        "enterprise.createDoc" => match need(ent) {
            Ok(e) => {
                e.create_doc();
                (true, "doc-create".into())
            }
            Err(r) => r,
        },
        "enterprise.docAddLine" => match need(ent) {
            Ok(e) => {
                e.add_line();
                (true, "doc-line-added".into())
            }
            Err(r) => r,
        },
        "enterprise.docSetLine" => match need(ent) {
            Ok(e) => {
                if let Some((left, val)) = text.split_once('=') {
                    if let Some((idxs, field)) = left.split_once(':') {
                        if let Ok(idx) = idxs.parse::<usize>() {
                            e.set_line(idx, field, val);
                        }
                    }
                }
                (true, "doc-line-set".into())
            }
            Err(r) => r,
        },
        "enterprise.docPostClose" => match need(ent) {
            Ok(e) => {
                e.commit(true, true);
                (true, format!("posted {}", e.edit.number))
            }
            Err(r) => r,
        },
        "enterprise.docWriteClose" => match need(ent) {
            Ok(e) => {
                e.commit(true, false);
                (true, format!("written {}", e.edit.number))
            }
            Err(r) => r,
        },
        "enterprise.docPost" => match need(ent) {
            Ok(e) => {
                e.commit(false, true);
                (true, "posted".into())
            }
            Err(r) => r,
        },
        "enterprise.docWrite" => match need(ent) {
            Ok(e) => {
                e.commit(false, false);
                (true, "written".into())
            }
            Err(r) => r,
        },
        "enterprise.docPostList" => match need(ent) {
            Ok(e) => {
                e.post_from_list();
                (true, "posted-from-list".into())
            }
            Err(r) => r,
        },
        "enterprise.openDoc" => match need(ent) {
            Ok(e) => {
                let idx: usize = text.trim().parse().unwrap_or(0);
                if e.open_doc(idx) {
                    (true, format!("opened {}", e.edit.number))
                } else {
                    (false, "no such doc row".into())
                }
            }
            Err(r) => r,
        },
        _ => (false, format!("unknown op {}", op)),
    }
}
