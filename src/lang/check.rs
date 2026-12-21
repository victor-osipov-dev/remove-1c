//! Syntax checking of 1C modules for the configurator message panel.
//!
//! The parser reports its first error as a string: lexer errors are
//! `"<line>:<column>: <message>"`, parser errors are `"line <n>: <message>"`.
//! [`check_module`] turns that into a structured [`Diagnostic`] so the UI can
//! show the position and message separately.

use super::parser::parse_module;
use crate::meta::{Configuration, MetadataObject};
use std::fmt;

/// One syntax error with a 1-based source position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub line: usize,
    /// 1-based column; 1 when the parser only reports a line.
    pub column: usize,
    pub message: String,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.column, self.message)
    }
}

/// Parses `source` and returns the syntax errors (empty when it is valid).
pub fn check_module(source: &str) -> Vec<Diagnostic> {
    match parse_module(source) {
        Ok(_) => Vec::new(),
        Err(error) => vec![diagnostic_from_error(&error)],
    }
}

/// Convenience predicate for editors: `true` when the module parses.
pub fn is_valid_module(source: &str) -> bool {
    parse_module(source).is_ok()
}

/// A syntax error attributed to a configuration object and, when it is
/// inside one, to the enclosing procedure/function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleDiagnostic {
    pub object: String,
    pub handler: Option<String>,
    pub diagnostic: Diagnostic,
}

impl fmt::Display for ModuleDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.object)?;
        if let Some(handler) = &self.handler {
            write!(f, ".{}", handler)?;
        }
        write!(f, ": {}", self.diagnostic)
    }
}

/// Checks the object module of every metadata object of `config`.
///
/// Form modules are not part of [`crate::meta::FormMeta`] yet, so only object
/// modules are checked.
pub fn check_configuration(config: &Configuration) -> Vec<ModuleDiagnostic> {
    let mut out = Vec::new();
    for object in &config.objects {
        out.extend(check_object_module(object));
    }
    out
}

/// Checks one metadata object module and attributes errors to handlers.
pub fn check_object_module(object: &MetadataObject) -> Vec<ModuleDiagnostic> {
    if object.module.trim().is_empty() {
        return Vec::new();
    }
    check_module(&object.module)
        .into_iter()
        .map(|diagnostic| ModuleDiagnostic {
            object: object.name.clone(),
            handler: enclosing_handler(&object.module, diagnostic.line),
            diagnostic,
        })
        .collect()
}

/// Name of the procedure/function containing `line` (1-based), if any.
///
/// 1C modules have no nested routines, so the last `Процедура`/`Функция`
/// before the line wins; `КонецПроцедуры`/`КонецФункции` clears it. Both the
/// Russian and English keywords are recognized, case-insensitively.
pub fn enclosing_handler(source: &str, line: usize) -> Option<String> {
    let mut handler = None;
    for (index, raw) in source.lines().enumerate() {
        if index + 1 > line {
            break;
        }
        let mut words = raw.split_whitespace();
        let Some(first) = words.next() else {
            continue;
        };
        match first.to_lowercase().as_str() {
            "процедура" | "procedure" | "функция" | "function" => {
                if let Some(name) = words.next() {
                    let name = name.split('(').next().unwrap_or(name);
                    if !name.is_empty() {
                        handler = Some(name.to_string());
                    }
                }
            }
            "конецпроцедуры" | "endprocedure" | "конецфункции" | "endfunction" => {
                handler = None;
            }
            _ => {}
        }
    }
    handler
}

fn diagnostic_from_error(error: &str) -> Diagnostic {    if let Some(rest) = error.strip_prefix("line ") {
        if let Some((number, message)) = rest.split_once(':') {
            if let Ok(line) = number.trim().parse::<usize>() {
                return Diagnostic {
                    line,
                    column: 1,
                    message: message.trim().to_string(),
                };
            }
        }
    }

    let mut parts = error.splitn(3, ':');
    if let (Some(line), Some(column), Some(message)) = (parts.next(), parts.next(), parts.next()) {
        if let (Ok(line), Ok(column)) = (line.trim().parse(), column.trim().parse()) {
            return Diagnostic {
                line,
                column,
                message: message.trim().to_string(),
            };
        }
    }

    Diagnostic {
        line: 1,
        column: 1,
        message: error.to_string(),
    }
}

/// Execution context declared by a module compilation directive
/// (`&НаКлиенте`, `&НаСервере`, ...).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcedureContext {
    Client,
    Server,
    ServerNoContext,
    ClientAtServerNoContext,
}

impl ProcedureContext {
    /// Parses a directive line such as `&НаСервереБезКонтекста`.
    pub fn from_directive(line: &str) -> Option<Self> {
        let directive = line.trim().strip_prefix('&')?.to_lowercase();
        match directive.split_whitespace().next().unwrap_or("") {
            "наклиенте" | "atclient" => Some(ProcedureContext::Client),
            "насервере" | "atserver" => Some(ProcedureContext::Server),
            "насерверебезконтекста" | "atservernocontext" => {
                Some(ProcedureContext::ServerNoContext)
            }
            "наклиентенасерверебезконтекста" | "atclientatservernocontext" => {
                Some(ProcedureContext::ClientAtServerNoContext)
            }
            _ => None,
        }
    }

    /// `true` when the context may access the infobase (server code).
    pub fn can_access_database(self) -> bool {
        self != ProcedureContext::Client
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ProcedureContext::Client => "Client",
            ProcedureContext::Server => "Server",
            ProcedureContext::ServerNoContext => "ServerNoContext",
            ProcedureContext::ClientAtServerNoContext => "ClientAtServerNoContext",
        }
    }
}

/// A procedure/function with a declared execution context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcedureContextInfo {
    pub name: String,
    /// Line of the `Процедура`/`Функция` declaration (1-based).
    pub line: usize,
    pub context: ProcedureContext,
}

/// Returns the context of every procedure that declares one with a directive.
pub fn procedure_contexts(source: &str) -> Vec<ProcedureContextInfo> {
    let mut out = Vec::new();
    let mut pending: Option<ProcedureContext> = None;
    for (index, raw) in source.lines().enumerate() {
        let line = index + 1;
        if let Some(context) = ProcedureContext::from_directive(raw) {
            pending = Some(context);
            continue;
        }
        if let Some(name) = routine_name(raw, ROUTINE_START) {
            if let Some(context) = pending.take() {
                out.push(ProcedureContextInfo { name, line, context });
            }
        } else if routine_name(raw, ROUTINE_END).is_some() {
            pending = None;
        }
    }
    out
}

/// One client/server context violation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextIssue {
    /// Enclosing procedure name.
    pub handler: String,
    pub line: usize,
    pub context: ProcedureContext,
    /// The server-only construct found in client code.
    pub construct: String,
    pub message: String,
}

impl fmt::Display for ContextIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}.{}: line {}: {}",
            self.context.as_str(),
            self.handler,
            self.line,
            self.message
        )
    }
}

/// Server-only constructs checked in client procedures (case-insensitive,
/// matched outside strings and comments): infobase collections, query objects
/// and object write/posting calls.
const SERVER_ONLY: &[&str] = &[
    "Справочники",
    "Документы",
    "Константы",
    "РегистрыНакопления",
    "РегистрыСведений",
    "ПланыВидовХарактеристик",
    "ПланыСчетов",
    "БизнесПроцессы",
    "Задачи",
    "Новый Запрос",
    ".Записать(",
    ".Провести(",
    ".Удалить(",
];

const ROUTINE_START: &[&str] = &["процедура", "procedure", "функция", "function"];
const ROUTINE_END: &[&str] = &[
    "конецпроцедуры",
    "endprocedure",
    "конецфункции",
    "endfunction",
];

fn routine_name(line: &str, keywords: &[&str]) -> Option<String> {
    let mut words = line.trim().split_whitespace();
    let keyword = words.next()?.to_lowercase();
    if !keywords.contains(&keyword.as_str()) {
        return None;
    }
    if keyword.starts_with("конец") || keyword.starts_with("end") {
        return Some(keyword);
    }
    let name = words.next()?;
    let name = name.split('(').next().unwrap_or(name);
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

/// Checks that `&НаКлиенте` procedures do not use server-only constructs
/// (infobase access, query objects, object writes).
///
/// This is a static heuristic over source text: strings and `//` comments are
/// ignored, but constructs built dynamically (for example through `Выполнить`)
/// are not detected. Procedures without a directive are not checked.
pub fn check_contexts(source: &str) -> Vec<ContextIssue> {
    let mut issues = Vec::new();
    let mut pending: Option<ProcedureContext> = None;
    let mut current: Option<(String, ProcedureContext)> = None;
    let mut in_string = false;

    for (index, raw) in source.lines().enumerate() {
        let line = index + 1;
        if let Some(context) = ProcedureContext::from_directive(raw) {
            pending = Some(context);
            in_string = false;
            continue;
        }
        if let Some(name) = routine_name(raw, ROUTINE_START) {
            current = pending.take().map(|context| (name, context));
            continue;
        }
        if routine_name(raw, ROUTINE_END).is_some() {
            current = None;
            pending = None;
            in_string = false;
            continue;
        }
        let code = strip_strings_and_comments(raw, &mut in_string);
        let Some((handler, context)) = &current else {
            continue;
        };
        if context.can_access_database() {
            continue;
        }
        let lower = code.to_lowercase();
        for construct in SERVER_ONLY {
            if lower.contains(&construct.to_lowercase()) {
                issues.push(ContextIssue {
                    handler: handler.clone(),
                    line,
                    context: *context,
                    construct: construct.to_string(),
                    message: format!(
                        "`{}` is not available in the client context",
                        construct
                    ),
                });
            }
        }
    }
    issues
}

/// Returns the code part of `line`, dropping string literals (tracked across
/// lines through `in_string`) and `//` comments.
fn strip_strings_and_comments(line: &str, in_string: &mut bool) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if *in_string {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                } else {
                    *in_string = false;
                }
            }
            continue;
        }
        match ch {
            '"' => *in_string = true,
            '/' if chars.peek() == Some(&'/') => break,
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_module_has_no_diagnostics() {
        let source = "Процедура Тест()\n\tСообщить(\"ok\");\nКонецПроцедуры";
        assert!(check_module(source).is_empty());
        assert!(is_valid_module(source));
    }

    #[test]
    fn lexer_errors_keep_line_and_column() {
        let source = "А = 1;\nБ = \"не закрыта";
        let diagnostics = check_module(source);
        assert_eq!(diagnostics.len(), 1);
        let diagnostic = &diagnostics[0];
        assert_eq!(diagnostic.line, 2);
        assert!(diagnostic.column > 1, "{}", diagnostic);
        assert!(
            diagnostic.message.contains("unterminated string"),
            "{}",
            diagnostic
        );
        assert!(diagnostic.to_string().starts_with("2:"));
        assert!(!is_valid_module(source));
    }

    #[test]
    fn parser_errors_get_line_one_column() {
        let diagnostics = check_module("А = ;");
        assert_eq!(diagnostics.len(), 1);
        let diagnostic = &diagnostics[0];
        assert_eq!(diagnostic.line, 1);
        assert_eq!(diagnostic.column, 1);
        assert!(
            diagnostic.message.contains("expected"),
            "{}",
            diagnostic
        );
    }

    #[test]
    fn unstructured_error_falls_back_to_first_position() {
        let diagnostic = diagnostic_from_error("something odd");
        assert_eq!(
            diagnostic,
            Diagnostic {
                line: 1,
                column: 1,
                message: "something odd".into(),
            }
        );
    }

    #[test]
    fn errors_are_attributed_to_enclosing_handler() {
        let module = "Процедура ОбработкаПроведения(Отказ)\n\tЕсли Истина Тогда\n\t\tА = ;\n\tКонецЕсли;\nКонецПроцедуры";
        let diagnostics = check_module(module);
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].line, 3);
        assert_eq!(
            enclosing_handler(module, diagnostics[0].line),
            Some("ОбработкаПроведения".into())
        );
        assert_eq!(enclosing_handler(module, 10), None);
        // English keywords work too.
        let english = "Function Test()\n  A = ;\nEndFunction";
        let diagnostics = check_module(english);
        assert_eq!(
            enclosing_handler(english, diagnostics[0].line),
            Some("Test".into())
        );
    }

    #[test]
    fn configuration_check_reports_object_and_handler() {
        let mut config = crate::meta::demo::demo_configuration();
        config.objects[0].module = "Процедура ПриЗаписи(Отказ)\n\tА = ;\nКонецПроцедуры".into();
        config.objects[1].module = "Процедура ОбработкаПроведения(Отказ)\n\tОтказ = Ложь;\nКонецПроцедуры".into();

        let diagnostics = check_configuration(&config);
        assert_eq!(diagnostics.len(), 1);
        let diagnostic = &diagnostics[0];
        assert_eq!(diagnostic.object, config.objects[0].name);
        assert_eq!(diagnostic.handler.as_deref(), Some("ПриЗаписи"));
        assert!(diagnostic.to_string().starts_with(&config.objects[0].name));
        assert!(diagnostic.to_string().contains("ПриЗаписи"));

        config.objects[0].module.clear();
        assert!(check_configuration(&config).is_empty());
        assert!(check_object_module(&config.objects[0]).is_empty());
    }

    #[test]
    fn client_procedures_cannot_use_server_constructs() {
        let source = "&НаКлиенте\nПроцедура ПриОткрытии()\n\tСправочники.Номенклатура.ПолучитьСсылку();\n\tТекст = \"Справочники в строке\"; // Справочники в комментарии\n\tЗапрос = Новый Запрос(\"ВЫБРАТЬ 1\");\nКонецПроцедуры\n";
        let issues = check_contexts(source);
        assert_eq!(issues.len(), 2, "{:?}", issues);
        assert_eq!(issues[0].handler, "ПриОткрытии");
        assert_eq!(issues[0].line, 3);
        assert_eq!(issues[0].context, ProcedureContext::Client);
        assert!(issues[0].message.contains("Справочники"));
        assert_eq!(issues[1].construct, "Новый Запрос");
        assert_eq!(issues[1].line, 5);
        assert!(issues[1].to_string().starts_with("Client.ПриОткрытии: line 5"));
    }

    #[test]
    fn server_and_undeclared_procedures_are_not_checked() {
        let source = "&НаСервере\nПроцедура ПриЗаписи()\n\tСправочники.Номенклатура.Записать();\nКонецПроцедуры\n\nПроцедура БезДирективы()\n\tСправочники.Номенклатура.Записать();\nКонецПроцедуры\n";
        assert!(check_contexts(source).is_empty());
    }

    #[test]
    fn multiline_strings_are_ignored_by_context_check() {
        let source = "&НаКлиенте\nПроцедура Т()\n\tА = \"начало\nСправочники\nконец\";\nКонецПроцедуры";
        assert!(check_contexts(source).is_empty());
    }

    #[test]
    fn procedure_contexts_are_collected() {
        let source = "&НаКлиенте\nПроцедура Клиент()\nКонецПроцедуры\n&НаСервереБезКонтекста\nФункция Сервер()\nКонецФункции\nПроцедура Без()\nКонецПроцедуры";
        let contexts = procedure_contexts(source);
        assert_eq!(contexts.len(), 2);
        assert_eq!(
            contexts[0],
            ProcedureContextInfo {
                name: "Клиент".into(),
                line: 2,
                context: ProcedureContext::Client,
            }
        );
        assert_eq!(contexts[1].context, ProcedureContext::ServerNoContext);
        assert!(!ProcedureContext::Client.can_access_database());
        assert!(ProcedureContext::Server.can_access_database());
        assert_eq!(
            ProcedureContext::from_directive("&НаКлиентеНаСервереБезКонтекста"),
            Some(ProcedureContext::ClientAtServerNoContext)
        );
        assert_eq!(ProcedureContext::from_directive("&Неизвестно"), None);
    }
}
