//! 1C:Enterprise built-in language: lexer, AST, parser, interpreter.
//!
//! This is the entry point for the gradually growing language core. The first
//! milestone covers module variables, procedures/functions, assignments,
//! expressions, `Если`, `Пока`, `Для`, `Для Каждого`, `Попытка`, arrays and
//! structures, string methods and core builtins (`Сообщить`, `Строка`, `Число`...).

pub mod lexer;
pub mod ast;
pub mod parser;
pub mod check;
pub mod debug;
pub mod debug_session;
pub mod interp;

#[cfg(test)]
mod tests_slice5;
#[cfg(test)]
mod tests_slice6;
#[cfg(test)]
mod tests_object_module;
#[cfg(test)]
mod tests_stdlib;
#[cfg(test)]
mod tests_stdlib_ext;
#[cfg(test)]
mod tests_bp_compat;
#[cfg(test)]
mod tests_platform_api;
#[cfg(test)]
mod tests_managers_api;
#[cfg(test)]
mod tests_w23a;
#[cfg(test)]
mod tests_w24c;
#[cfg(test)]
mod tests_w25b;
#[cfg(test)]
mod tests_w26a;
#[cfg(test)]
mod tests_w26b;
#[cfg(test)]
mod tests_w26c;
#[cfg(test)]
mod tests_w26d;
#[cfg(test)]
mod tests_w28c;
#[cfg(test)]
mod tests_w30c;

pub use interp::{
    DocumentEvent, DocumentEventOutcome, FormCommandContext, FormContext, FormElementContext,
    FormEvent, FormEventInput, FormEventOutcome, FormRunOutcome, Interp, LangError, RunResult,
};
pub use lexer::{tokenize, Kw, Token};
pub use parser::{parse_expression, parse_module};
pub use check::{
    check_configuration, check_contexts, check_module, check_object_module, enclosing_handler,
    is_valid_module, procedure_contexts, ContextIssue, Diagnostic, ModuleDiagnostic,
    ProcedureContext, ProcedureContextInfo,
};
pub use debug::{
    Breakpoint, DebugCommand, DebugPosition, DebugTrace, Debugger, Pause, PauseReason, StackFrame,
    StepMode, TraceEntry,
};

/// Parse and execute a 1C module, recording a [`DebugTrace`] of every
/// executed statement (line, routine, depth and local variables) for
/// post-mortem stepping in the debugger.
pub fn trace_module(source: &str) -> Result<DebugTrace, LangError> {
    let module = parse_module(source).map_err(LangError::Parse)?;
    let mut interp = Interp::new();
    interp.enable_trace();
    interp.run(&module)?;
    Ok(interp.take_trace())
}

/// Parse and execute a 1C module; returns printed messages and global variables.
pub fn run_module(source: &str) -> Result<RunResult, LangError> {
    let module = parse_module(source).map_err(LangError::Parse)?;
    let mut interp = Interp::new();
    interp.run(&module)?;
    Ok(interp.into_result())
}

/// Parse and execute a 1C module with a read-only `Db` context available to
/// query objects (`Новый Запрос`, `Выполнить`, `Выбрать`, ...) and to the data
/// collections (writes raise a runtime error).
pub fn run_module_with_db(db: &crate::core::Db, source: &str) -> Result<RunResult, LangError> {
    let module = parse_module(source).map_err(LangError::Parse)?;
    let mut interp = Interp::new();
    interp.run_with_db(db, &module)?;
    Ok(interp.into_result())
}

/// Parse and execute a 1C module with a mutable `Db` working copy. Changes are
/// committed back on success and rolled back on error.
pub fn run_module_with_db_mut(
    db: &mut crate::core::Db,
    source: &str,
) -> Result<RunResult, LangError> {
    let module = parse_module(source).map_err(LangError::Parse)?;
    let mut interp = Interp::new();
    interp.run_with_db_mut(db, &module)?;
    Ok(interp.into_result())
}

/// Parse and execute a 1C module source with a read-only `Db` context and an
/// applied managed-form context (`ИмяФормы`, `ЭтаФорма`, collections,
/// attributes/parameters and the object module of a report/data processor).
pub fn run_module_with_db_with_form(
    db: &crate::core::Db,
    source: &str,
    form: &FormContext,
) -> Result<FormRunOutcome, LangError> {
    let module = parse_module(source).map_err(LangError::Parse)?;
    let mut interp = Interp::new();
    interp.apply_form_context(form);
    interp.run_with_db(db, &module)?;
    Ok(interp.into_form_outcome())
}

/// Parse and execute a 1C module source with a mutable `Db` working copy and
/// an applied managed-form context. Returns both the run result and the form
/// context after the run so the caller can bind changes back to the form.
pub fn run_module_with_db_mut_with_form(
    db: &mut crate::core::Db,
    source: &str,
    form: &FormContext,
) -> Result<FormRunOutcome, LangError> {
    let module = parse_module(source).map_err(LangError::Parse)?;
    let mut interp = Interp::new();
    interp.apply_form_context(form);
    interp.run_with_db_mut(db, &module)?;
    Ok(interp.into_form_outcome())
}

/// Run one document object module event (`ПередЗаписью`, `ПриЗаписи`,
/// `ОбработкаПроведения`) against `db`; see [`Interp::run_document_event`].
pub fn run_document_event(
    db: &mut crate::core::Db,
    doc_type: &str,
    doc: &crate::core::DocumentObject,
    module_source: &str,
    event: DocumentEvent,
) -> Result<DocumentEventOutcome, LangError> {
    Interp::run_document_event(db, doc_type, doc, module_source, event)
}
