//! Query lexer (Russian and English keywords are matched case-insensitively
//! by the parser, so words are emitted as plain identifiers).

use super::QueryError;

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Ident(String),
    Number(f64),
    Str(String),
    DateLit(String),
    Param(String),
    Plus,
    Minus,
    Star,
    Slash,
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
    LParen,
    RParen,
    LBrace,
    RBrace,
    Comma,
    Dot,
    Semicolon,
    Eof,
}

fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || c == '_'
}

fn is_ident_continue(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

pub fn tokenize(src: &str) -> Result<Vec<Tok>, QueryError> {
    let chars: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    let n = chars.len();
    while i < n {
        let c = chars[i];
        // `|` is the 1C multiline-string continuation marker; query text
        // assembled from BSL string literals keeps it at line starts (and
        // sometimes before keywords inside a line), so the query lexer treats
        // it as whitespace outside string/date literals.
        if c.is_whitespace() || c == '|' {
            i += 1;
            continue;
        }
        // `{ВЫБРАТЬ ...}` query extension blocks (produced by ЗУП query
        // builders for DCS field extensions) are auxiliary metadata for the
        // data composition system; skip them when executing the query.
        if c == '{' {
            // `{ ... }` around join clauses is 1C join-group syntax: its
            // contents are ordinary query text and only the brace itself is
            // ignored. A block starting with `ВЫБРАТЬ`/`SELECT` is a DCS query
            // extension (auxiliary field metadata) and is skipped entirely.
            let mut j = i + 1;
            while j < n && chars[j].is_whitespace() {
                j += 1;
            }
            let mut word = String::new();
            while j < n && (chars[j].is_alphanumeric() || chars[j] == '_') {
                word.push(chars[j]);
                j += 1;
            }
            let lower = word.to_lowercase();
            if lower == "выбрать" || lower == "select" {
                let mut depth = 1usize;
                i += 1;
                while i < n && depth > 0 {
                    match chars[i] {
                        '"' => {
                            i += 1;
                            while i < n {
                                if chars[i] == '"' {
                                    if i + 1 < n && chars[i + 1] == '"' {
                                        i += 2;
                                        continue;
                                    }
                                    i += 1;
                                    break;
                                }
                                i += 1;
                            }
                        }
                        '{' => {
                            depth += 1;
                            i += 1;
                        }
                        '}' => {
                            depth -= 1;
                            i += 1;
                        }
                        _ => i += 1,
                    }
                }
                if depth > 0 {
                    return Err(QueryError::Syntax("unterminated '{' query block".into()));
                }
            } else {
                out.push(Tok::LBrace);
                i += 1;
            }
            continue;
        }
        if c == '}' {
            out.push(Tok::RBrace);
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < n && chars[i + 1] == '/' {
            while i < n && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < n && chars[i + 1] == '*' {
            i += 2;
            let mut closed = false;
            while i + 1 < n {
                if chars[i] == '*' && chars[i + 1] == '/' {
                    i += 2;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(QueryError::Syntax("unterminated block comment".into()));
            }
            continue;
        }
        if c == '"' {
            i += 1;
            let mut s = String::new();
            let mut closed = false;
            while i < n {
                let ch = chars[i];
                if ch == '"' {
                    if i + 1 < n && chars[i + 1] == '"' {
                        s.push('"');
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
                return Err(QueryError::Syntax("unterminated string".into()));
            }
            out.push(Tok::Str(s));
            continue;
        }
        if c == '\'' {
            i += 1;
            let mut s = String::new();
            let mut closed = false;
            while i < n {
                let ch = chars[i];
                if ch == '\'' {
                    i += 1;
                    closed = true;
                    break;
                }
                s.push(ch);
                i += 1;
            }
            if !closed {
                return Err(QueryError::Syntax("unterminated date literal".into()));
            }
            if (s.len() != 8 && s.len() != 14) || !s.chars().all(|d| d.is_ascii_digit()) {
                return Err(QueryError::Syntax(format!(
                    "date literal must have 8 or 14 digits: '{}'",
                    s
                )));
            }
            out.push(Tok::DateLit(s));
            continue;
        }
        if c.is_ascii_digit() {
            let mut s = String::new();
            while i < n && chars[i].is_ascii_digit() {
                s.push(chars[i]);
                i += 1;
            }
            if i + 1 < n
                && (chars[i] == '.' || chars[i] == ',')
                && chars[i + 1].is_ascii_digit()
            {
                s.push('.');
                i += 1;
                while i < n && chars[i].is_ascii_digit() {
                    s.push(chars[i]);
                    i += 1;
                }
            }
            let v = s
                .parse::<f64>()
                .map_err(|_| QueryError::Syntax(format!("bad number '{}'", s)))?;
            out.push(Tok::Number(v));
            continue;
        }
        if is_ident_start(c) {
            let start = i;
            i += 1;
            while i < n && is_ident_continue(chars[i]) {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            out.push(Tok::Ident(word));
            continue;
        }
        if c == '&' {
            i += 1;
            if i < n && is_ident_start(chars[i]) {
                let start = i;
                i += 1;
                while i < n && is_ident_continue(chars[i]) {
                    i += 1;
                }
                let name: String = chars[start..i].iter().collect();
                out.push(Tok::Param(name));
            } else {
                return Err(QueryError::Syntax(
                    "expected parameter name after '&'".into(),
                ));
            }
            continue;
        }
        let next = if i + 1 < n { Some(chars[i + 1]) } else { None };
        let (tok, len) = match (c, next) {
            ('<', Some('>')) => (Tok::Ne, 2),
            ('<', Some('=')) => (Tok::Le, 2),
            ('>', Some('=')) => (Tok::Ge, 2),
            ('!', Some('=')) => (Tok::Ne, 2),
            ('+', _) => (Tok::Plus, 1),
            ('-', _) => (Tok::Minus, 1),
            ('*', _) => (Tok::Star, 1),
            ('/', _) => (Tok::Slash, 1),
            ('=', _) => (Tok::Eq, 1),
            ('<', _) => (Tok::Lt, 1),
            ('>', _) => (Tok::Gt, 1),
            ('(', _) => (Tok::LParen, 1),
            (')', _) => (Tok::RParen, 1),
            (',', _) => (Tok::Comma, 1),
            ('.', _) => (Tok::Dot, 1),
            (';', _) => (Tok::Semicolon, 1),
            _ => {
                return Err(QueryError::Syntax(format!(
                    "unexpected character '{}'",
                    c
                )))
            }
        };
        out.push(tok);
        i += len;
    }
    out.push(Tok::Eof);
    Ok(out)
}
