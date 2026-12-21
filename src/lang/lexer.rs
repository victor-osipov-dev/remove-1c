//! Lexer for the 1C built-in language (Russian and English keyword spellings).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kw {
    Var,          // Перем
    Procedure,    // Процедура
    EndProcedure, // КонецПроцедуры
    Function,     // Функция
    EndFunction,  // КонецФункции
    If,           // Если
    Then,         // Тогда
    ElsIf,        // ИначеЕсли
    Else,         // Иначе
    EndIf,        // КонецЕсли
    While,        // Пока
    Do,           // Цикл
    EndDo,        // КонецЦикла
    For,          // Для
    Each,         // Каждого
    In,           // Из
    To,           // По
    Return,       // Возврат
    Break,        // Прервать
    Continue,     // Продолжить
    Try,          // Попытка
    Except,       // Исключение
    EndTry,       // КонецПопытки
    Raise,        // ВызватьИсключение
    New,          // Новый
    True,         // Истина
    False,        // Ложь
    Undefined,    // Неопределено
    Null,         // Null
    And,          // И
    Or,           // Или
    Not,          // Не
    Val,          // Знач
    Export,       // Экспорт
}

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Kw(Kw),
    Ident(String),
    Number(f64),
    Str(String),
    DateLit(String),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Assign, // =
    Eq,     // =
    Ne,     // <>
    Lt,
    Gt,
    Le,
    Ge,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Comma,
    Semicolon,
    Dot,
    Question,
    Eof,
}

impl Tok {
    pub fn describe(&self) -> String {
        match self {
            Tok::Kw(k) => format!("keyword {:?}", k),
            Tok::Ident(s) => format!("identifier {}", s),
            Tok::Number(n) => format!("number {}", n),
            Tok::Str(s) => format!("string {:?}", s),
            Tok::DateLit(s) => format!("date literal {}", s),
            Tok::Eof => "end of file".into(),
            other => format!("{:?}", other),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Token {
    pub tok: Tok,
    pub line: usize,
    pub col: usize,
    /// For number tokens written with a decimal comma (`0,2`), the original
    /// text; lets the parser re-split the token when the comma is really an
    /// argument separator (as inside `?(Условие,0,2)`).
    pub comma_raw: Option<String>,
}

fn keyword(word: &str) -> Option<Kw> {
    let w = word.to_lowercase();
    Some(match w.as_str() {
        "перем" | "var" => Kw::Var,
        "процедура" | "procedure" => Kw::Procedure,
        "конецпроцедуры" | "endprocedure" => Kw::EndProcedure,
        "функция" | "function" => Kw::Function,
        "конецфункции" | "endfunction" => Kw::EndFunction,
        "если" | "if" => Kw::If,
        "тогда" | "then" => Kw::Then,
        "иначеесли" | "elsif" => Kw::ElsIf,
        "иначе" | "else" => Kw::Else,
        "конецесли" | "endif" => Kw::EndIf,
        "пока" | "while" => Kw::While,
        "цикл" | "do" => Kw::Do,
        "конеццикла" | "enddo" => Kw::EndDo,
        "для" | "for" => Kw::For,
        "каждого" | "each" => Kw::Each,
        "из" | "in" => Kw::In,
        "по" | "to" => Kw::To,
        "возврат" | "return" => Kw::Return,
        "прервать" | "break" => Kw::Break,
        "продолжить" | "continue" => Kw::Continue,
        "попытка" | "try" => Kw::Try,
        "исключение" | "except" => Kw::Except,
        "конецпопытки" | "endtry" => Kw::EndTry,
        "вызватьисключение" | "raise" => Kw::Raise,
        "новый" | "new" => Kw::New,
        "истина" | "true" => Kw::True,
        "ложь" | "false" => Kw::False,
        "неопределено" | "undefined" => Kw::Undefined,
        "null" => Kw::Null,
        "и" | "and" => Kw::And,
        "или" | "or" => Kw::Or,
        "не" | "not" => Kw::Not,
        "знач" | "val" => Kw::Val,
        "экспорт" | "export" => Kw::Export,
        _ => return None,
    })
}

fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || c == '_'
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Context used to evaluate `#Если` preprocessor conditions. Defaults to the
/// server compilation context (`Сервер` = true, client flags = false).
#[derive(Debug, Clone, Copy)]
pub struct PreprocContext {
    pub server: bool,
    pub thick_client: bool,
    pub external_connection: bool,
    pub client: bool,
    pub thin_client: bool,
    pub web_client: bool,
}

impl Default for PreprocContext {
    fn default() -> Self {
        PreprocContext {
            server: true,
            thick_client: true,
            external_connection: true,
            client: false,
            thin_client: false,
            web_client: false,
        }
    }
}

impl PreprocContext {
    fn lookup(&self, name: &str) -> bool {
        match name.to_lowercase().as_str() {
            "сервер" | "server" => self.server,
            "толстыйклиентобычноеприложение" | "thickclientordinaryapplication" => {
                self.thick_client
            }
            "внешнеесоединение" | "externalconnection" => self.external_connection,
            "клиент" | "client" => self.client,
            "тонкийклиент" | "thinclient" => self.thin_client,
            "вебклиент" | "webclient" => self.web_client,
            "истина" | "true" => true,
            "ложь" | "false" => false,
            _ => false,
        }
    }
}

struct CondParser<'a> {
    tokens: Vec<String>,
    pos: usize,
    ctx: &'a PreprocContext,
}

impl<'a> CondParser<'a> {
    fn parse(tokens: Vec<String>, ctx: &'a PreprocContext) -> bool {
        let mut p = CondParser {
            tokens,
            pos: 0,
            ctx,
        };
        p.or()
    }

    fn peek(&self) -> Option<&str> {
        self.tokens.get(self.pos).map(|s| s.as_str())
    }

    fn eat_word(&mut self, words: &[&str]) -> bool {
        if let Some(t) = self.peek() {
            if words.contains(&t) {
                self.pos += 1;
                return true;
            }
        }
        false
    }

    fn or(&mut self) -> bool {
        let mut v = self.and();
        while self.eat_word(&["или", "or"]) {
            let r = self.and();
            v = v || r;
        }
        v
    }

    fn and(&mut self) -> bool {
        let mut v = self.not();
        while self.eat_word(&["и", "and"]) {
            let r = self.not();
            v = v && r;
        }
        v
    }

    fn not(&mut self) -> bool {
        if self.eat_word(&["не", "not"]) {
            return !self.not();
        }
        self.primary()
    }

    fn primary(&mut self) -> bool {
        match self.peek().map(|s| s.to_string()) {
            Some(t) if t == "(" => {
                self.pos += 1;
                let v = self.or();
                self.eat_word(&[")"]);
                v
            }
            Some(t) => {
                self.pos += 1;
                self.ctx.lookup(&t)
            }
            None => false,
        }
    }
}

fn split_cond_tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if ch == '(' || ch == ')' {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur).to_lowercase());
            }
            out.push(ch.to_string());
        } else if ch.is_alphanumeric() || ch == '_' {
            cur.push(ch);
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur).to_lowercase());
        }
    }
    if !cur.is_empty() {
        out.push(cur.to_lowercase());
    }
    out
}

struct PreprocFrame {
    parent_active: bool,
    this_active: bool,
    any_taken: bool,
}

/// Filters inactive `#Если`/`#ИначеЕсли`/`#Иначе` branches, preserving line
/// numbers (replaced lines become empty lines). `#Область`, `#Вставка` and
/// `#Удаление` directive lines are dropped while their contents are kept.
pub fn preprocess(src: &str, ctx: &PreprocContext) -> String {
    let mut out = String::with_capacity(src.len());
    let mut stack: Vec<PreprocFrame> = Vec::new();
    let mut in_string = false;
    let mut in_block_comment = false;
    let active_now = |stack: &Vec<PreprocFrame>| stack.last().map(|f| f.this_active).unwrap_or(true);

    for raw_line in src.split_inclusive('\n') {
        let (line, ending) = match raw_line.strip_suffix('\n') {
            Some(rest) => {
                let (l, e) = match rest.strip_suffix('\r') {
                    Some(r) => (r, "\r\n"),
                    None => (rest, "\n"),
                };
                (l, e)
            }
            None => (raw_line, ""),
        };
        let trimmed = line.trim_start_matches('\u{feff}').trim_start();
        if !in_string && !in_block_comment && trimmed.starts_with('#') {
            let body = &trimmed[1..];
            let word_end = body
                .find(|c: char| c.is_whitespace())
                .unwrap_or(body.len());
            let mut directive = body[..word_end].to_lowercase();
            let rest = body[word_end..].trim();
            let mut corrupt_tail = false;
            // Some extracted modules carry binary garbage glued to a directive
            // (`#КонецЕсли137be9dd91,`). Recognize the directive prefix and
            // ignore the corrupt remainder of the module.
            if !matches!(
                directive.as_str(),
                "если"
                    | "if"
                    | "иначеесли"
                    | "elsif"
                    | "иначе"
                    | "else"
                    | "конецесли"
                    | "endif"
                    | "область"
                    | "region"
                    | "конецобласти"
                    | "endregion"
                    | "вставка"
                    | "конецвставки"
                    | "удаление"
                    | "конецудаления"
            ) {
                for kw in [
                    "конецесли",
                    "конецобласти",
                    "конецвставки",
                    "конецудаления",
                    "иначеесли",
                    "область",
                    "вставка",
                    "удаление",
                    "иначе",
                    "если",
                    "endif",
                    "endregion",
                    "elsif",
                    "region",
                    "else",
                    "if",
                ] {
                    if let Some(suffix) = directive.strip_prefix(kw) {
                        if suffix
                            .chars()
                            .next()
                            .map(|c| !c.is_whitespace() && c != '/' && c != ';')
                            .unwrap_or(false)
                        {
                            directive = kw.to_string();
                            corrupt_tail = true;
                            break;
                        }
                    }
                }
            }
            match directive.as_str() {
                "если" | "if" => {
                    let parent = active_now(&stack);
                    let cond = parent
                        && CondParser::parse(split_cond_tokens(rest), ctx);
                    stack.push(PreprocFrame {
                        parent_active: parent,
                        this_active: cond,
                        any_taken: cond,
                    });
                }
                "иначеесли" | "elsif" => {
                    if let Some(frame) = stack.last_mut() {
                        let cond = if frame.parent_active && !frame.any_taken {
                            CondParser::parse(split_cond_tokens(rest), ctx)
                        } else {
                            false
                        };
                        frame.this_active = cond;
                        if cond {
                            frame.any_taken = true;
                        }
                    }
                }
                "иначе" | "else" => {
                    if let Some(frame) = stack.last_mut() {
                        let active = frame.parent_active && !frame.any_taken;
                        frame.this_active = active;
                        frame.any_taken = true;
                    }
                }
                "конецесли" | "endif" => {
                    stack.pop();
                }
                _ => {}
            }
            out.push_str(ending);
            if corrupt_tail {
                break;
            }
            continue;
        }
        if active_now(&stack) {
            // Track string/block-comment state so `#` inside literals or
            // comments is not mistaken for a directive on later lines.
            let bytes: Vec<char> = line.chars().collect();
            let mut i = 0;
            while i < bytes.len() {
                let c = bytes[i];
                if in_block_comment {
                    if c == '*' && i + 1 < bytes.len() && bytes[i + 1] == '/' {
                        in_block_comment = false;
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                if in_string {
                    if c == '"' {
                        if i + 1 < bytes.len() && bytes[i + 1] == '"' {
                            i += 2;
                            continue;
                        }
                        in_string = false;
                    }
                    i += 1;
                    continue;
                }
                if c == '"' {
                    in_string = true;
                    i += 1;
                    continue;
                }
                if c == '/' && i + 1 < bytes.len() && bytes[i + 1] == '/' {
                    break;
                }
                if c == '/' && i + 1 < bytes.len() && bytes[i + 1] == '*' {
                    in_block_comment = true;
                    i += 2;
                    continue;
                }
                i += 1;
            }
            out.push_str(line);
            out.push_str(ending);
        } else {
            out.push_str(ending);
        }
    }
    out
}

/// Tokenize 1C source in the default (server) preprocessor context.
pub fn tokenize(src: &str) -> Result<Vec<Token>, (String, usize, usize)> {
    tokenize_with_context(src, &PreprocContext::default())
}

/// Tokenize 1C source after filtering preprocessor branches for `ctx`.
/// `#` directive lines (other than recognized `#Если` family) and `&`
/// compilation directives (`&НаСервере`, `&НаКлиенте`, ...) are skipped until
/// the end of line.
pub fn tokenize_with_context(
    src: &str,
    ctx: &PreprocContext,
) -> Result<Vec<Token>, (String, usize, usize)> {
    let processed = preprocess(src, ctx);
    let chars: Vec<char> = processed.chars().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut col = 1usize;
    let n = chars.len();

    let err = |msg: &str, l: usize, c: usize| (msg.to_string(), l, c);

    while i < n {
        let c = chars[i];
        if c == '\n' {
            i += 1;
            line += 1;
            col = 1;
            continue;
        }
        if c.is_whitespace() || c == '\u{feff}' || c == '\0' || c == '|' {
            i += 1;
            col += 1;
            continue;
        }
        // Line comment
        if c == '/' && i + 1 < n && chars[i + 1] == '/' {
            while i < n && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        // Block comment
        if c == '/' && i + 1 < n && chars[i + 1] == '*' {
            i += 2;
            col += 2;
            let mut closed = false;
            while i < n {
                if chars[i] == '*' && i + 1 < n && chars[i + 1] == '/' {
                    i += 2;
                    col += 2;
                    closed = true;
                    break;
                }
                if chars[i] == '\n' {
                    line += 1;
                    col = 1;
                } else {
                    col += 1;
                }
                i += 1;
            }
            if !closed {
                return Err(err("unterminated block comment", line, col));
            }
            continue;
        }
        // Preprocessor directive: skip the rest of the line.
        if c == '#' {
            while i < n && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        // Compilation/execution directive (`&НаСервере`, `&НаКлиенте`, ...):
        // skip the rest of the line. `&` has no other meaning in the language
        // (query parameters live inside string literals).
        if c == '&' {
            while i < n && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        let start_col = col;
        // String literal "..."
        if c == '"' {
            i += 1;
            col += 1;
            let mut s = String::new();
            let mut closed = false;
            while i < n {
                let ch = chars[i];
                if ch == '"' {
                    if i + 1 < n && chars[i + 1] == '"' {
                        s.push('"');
                        i += 2;
                        col += 2;
                        continue;
                    }
                    i += 1;
                    col += 1;
                    closed = true;
                    break;
                }
                if ch == '\n' {
                    s.push('\n');
                    line += 1;
                    col = 1;
                } else {
                    s.push(ch);
                    col += 1;
                }
                i += 1;
            }
            if !closed {
                return Err(err("unterminated string", line, start_col));
            }
            out.push(Token {
                tok: Tok::Str(s),
                line,
                col: start_col,
                comma_raw: None,
            });
            continue;
        }
        // Date literal 'YYYYMMDDHHMMSS'
        if c == '\'' {
            i += 1;
            col += 1;
            let mut s = String::new();
            let mut closed = false;
            while i < n {
                let ch = chars[i];
                if ch == '\'' {
                    i += 1;
                    col += 1;
                    closed = true;
                    break;
                }
                s.push(ch);
                col += 1;
                i += 1;
            }
            if !closed {
                return Err(err("unterminated date literal", line, start_col));
            }
            let digit_count = s.chars().filter(|c| c.is_ascii_digit()).count();
            let valid_chars = s
                .chars()
                .all(|c| c.is_ascii_digit() || matches!(c, '-' | '.' | ':' | ' ' | 'T' | 't'));
            if !matches!(digit_count, 8 | 12 | 14) || !valid_chars {
                return Err(err("date literal must have 8, 12 or 14 digits", line, start_col));
            }
            out.push(Token {
                tok: Tok::DateLit(s),
                line,
                col: start_col,
                comma_raw: None,
            });
            continue;
        }
        // Number
        if c.is_ascii_digit() {
            let mut s = String::new();
            while i < n && chars[i].is_ascii_digit() {
                s.push(chars[i]);
                i += 1;
                col += 1;
            }
            let mut comma_raw = None;
            // Decimal part: '.' or ',' followed by a digit.
            // A comma is not a decimal separator when the digits after it are
            // immediately followed by a dotted fractional part: in
            // `?(Условие = 365,30.4,30.5)` the first comma separates the
            // condition from the literal `30.4` (found in УПП 1.3).
            let comma_starts_dotted_number = i + 1 < n && chars[i] == ',' && {
                let mut j = i + 1;
                while j < n && chars[j].is_ascii_digit() {
                    j += 1;
                }
                j + 1 < n && chars[j] == '.' && chars[j + 1].is_ascii_digit()
            };
            if i + 1 < n
                && (chars[i] == '.' || chars[i] == ',')
                && chars[i + 1].is_ascii_digit()
                && !comma_starts_dotted_number
            {
                let sep = chars[i];
                s.push('.');
                i += 1;
                col += 1;
                while i < n && chars[i].is_ascii_digit() {
                    s.push(chars[i]);
                    i += 1;
                    col += 1;
                }
                if sep == ',' {
                    comma_raw = Some(s.replace('.', ","));
                }
            }
            let v: f64 = s
                .parse()
                .map_err(|_| err("bad number", line, start_col))?;
            out.push(Token {
                tok: Tok::Number(v),
                line,
                col: start_col,
                comma_raw,
            });
            continue;
        }
        // Identifier / keyword
        if is_ident_start(c) {
            let mut s = String::new();
            while i < n && is_ident_char(chars[i]) {
                s.push(chars[i]);
                i += 1;
                col += 1;
            }
            let tok = match keyword(&s) {
                Some(k) => Tok::Kw(k),
                None => Tok::Ident(s),
            };
            out.push(Token {
                tok,
                line,
                col: start_col,
                comma_raw: None,
            });
            continue;
        }
        // Operators and punctuation
        let next = if i + 1 < n { Some(chars[i + 1]) } else { None };
        let (tok, len) = match (c, next) {
            ('<', Some('>')) => (Tok::Ne, 2),
            ('<', Some('=')) => (Tok::Le, 2),
            ('>', Some('=')) => (Tok::Ge, 2),
            ('+', _) => (Tok::Plus, 1),
            ('-', _) => (Tok::Minus, 1),
            ('*', _) => (Tok::Star, 1),
            ('/', _) => (Tok::Slash, 1),
            ('%', _) => (Tok::Percent, 1),
            ('=', _) => (Tok::Assign, 1),
            ('<', _) => (Tok::Lt, 1),
            ('>', _) => (Tok::Gt, 1),
            ('(', _) => (Tok::LParen, 1),
            (')', _) => (Tok::RParen, 1),
            ('[', _) => (Tok::LBracket, 1),
            (']', _) => (Tok::RBracket, 1),
            (',', _) => (Tok::Comma, 1),
            (';', _) => (Tok::Semicolon, 1),
            ('.', _) => (Tok::Dot, 1),
            ('?', _) => (Tok::Question, 1),
            _ => return Err(err(&format!("unexpected character {:?}", c), line, start_col)),
        };
        out.push(Token {
            tok,
            line,
            col: start_col,
            comma_raw: None,
        });
        i += len;
        col += len;
    }
    out.push(Token {
        tok: Tok::Eof,
        line,
        col,
        comma_raw: None,
    });
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexes_basic_constructs() {
        let t = tokenize("Перем А, Б;\nА = 10,5 + \"x\"\"y\"; // comment\n").unwrap();
        assert!(matches!(t[0].tok, Tok::Kw(Kw::Var)));
        assert_eq!(t[1].tok, Tok::Ident("А".into()));
        assert_eq!(t[3].tok, Tok::Ident("Б".into()));
        assert_eq!(t[7].tok, Tok::Number(10.5));
        assert_eq!(t[9].tok, Tok::Str("x\"y".into()));
        assert_eq!(t.last().unwrap().tok, Tok::Eof);
    }

    #[test]
    fn number_with_comma_vs_argument_separator() {
        let t = tokenize("Ф(1, 2); Ф(1,2);").unwrap();
        // first call: two arguments (space after comma)
        assert_eq!(t[2].tok, Tok::Number(1.0));
        assert_eq!(t[3].tok, Tok::Comma);
        assert_eq!(t[4].tok, Tok::Number(2.0));
        // second call: comma binds into the number 1.2 (1C lexer rule)
        assert_eq!(t[9].tok, Tok::Number(1.2));
    }

    #[test]
    fn lexes_date_literal_and_comment() {
        let t = tokenize("Д = '20261215131913'; /* a\nb */").unwrap();
        assert_eq!(t[2].tok, Tok::DateLit("20261215131913".into()));
        assert_eq!(t.last().unwrap().tok, Tok::Eof);
    }

    #[test]
    fn comma_before_dotted_decimal_is_argument_separator() {
        let t = tokenize("?(У = 365,30.4,30.5);").unwrap();
        // `365`, then comma, then `30.4`, then comma, then `30.5`.
        let toks: Vec<&Tok> = t.iter().map(|t| &t.tok).collect();
        assert_eq!(toks[0], &Tok::Question);
        assert_eq!(toks[1], &Tok::LParen);
        assert_eq!(toks[2], &Tok::Ident("У".into()));
        assert_eq!(toks[3], &Tok::Assign);
        assert_eq!(toks[4], &Tok::Number(365.0));
        assert_eq!(toks[5], &Tok::Comma);
        assert_eq!(toks[6], &Tok::Number(30.4));
        assert_eq!(toks[7], &Tok::Comma);
        assert_eq!(toks[8], &Tok::Number(30.5));
        assert_eq!(toks[9], &Tok::RParen);
    }
}
