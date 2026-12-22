//! Debugger state for the 1C language (breakpoints, stepping, call stack).
//!
//! [`Debugger`] is the state machine between an executor and the debugger UI:
//! the executor reports routine entry/exit and each statement through
//! [`Debugger::enter_routine`], [`Debugger::leave_routine`] and
//! [`Debugger::on_statement`]; the UI sends [`DebugCommand`]s and reads the
//! current [`Pause`] (position, reason, stack snapshot).
//!
//! Stepping follows the usual debugger rules:
//! * `StepInto` stops at the next statement, including inside a called routine;
//! * `StepOver` stops in the same or a shallower frame (a call is executed);
//! * `StepOut` stops after the current routine returns to its caller.
//!
//! Breakpoints may be conditional: the condition text is evaluated by the
//! executor (it closes over the current variables) and a breakpoint pauses
//! only when it returns `true`.

use std::collections::BTreeMap;

use crate::core::Value;

/// A source breakpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Breakpoint {
    pub line: usize,
    pub enabled: bool,
    /// Optional 1C expression; evaluated by the executor.
    pub condition: Option<String>,
}

/// Requested stepping mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StepMode {
    #[default]
    Continue,
    StepInto,
    StepOver,
    StepOut,
}

/// One frame of the call stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackFrame {
    /// Procedure/function name; the module body has no routine.
    pub routine: Option<String>,
    pub line: usize,
    /// 0-based call depth.
    pub depth: usize,
}

/// Where execution currently is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugPosition {
    pub routine: Option<String>,
    pub line: usize,
    pub depth: usize,
}

/// Why execution paused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PauseReason {
    Breakpoint { line: usize, condition: Option<String> },
    Step,
    PauseRequest,
}

/// A pause snapshot shown by the debugger UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pause {
    pub reason: PauseReason,
    pub position: DebugPosition,
    /// Stack at the moment of the pause (innermost last).
    pub stack: Vec<StackFrame>,
}

/// Commands sent by the debugger UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DebugCommand {
    Continue,
    StepInto,
    StepOver,
    StepOut,
    /// Pause at the next statement.
    Pause,
    /// Terminate debugging.
    Stop,
}

/// One executed statement recorded by the interpreter.
#[derive(Debug, Clone, PartialEq)]
pub struct TraceEntry {
    pub line: usize,
    /// Routine containing the statement (`None` for the module body).
    pub routine: Option<String>,
    /// 0-based call depth.
    pub depth: usize,
    /// Variables of the innermost frame at that moment.
    pub locals: BTreeMap<String, Value>,
}

/// Post-mortem execution trace: the debugger UI can step forward/back through
/// the statements and inspect the variables of each step.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DebugTrace {
    pub entries: Vec<TraceEntry>,
}

impl DebugTrace {
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entry(&self, index: usize) -> Option<&TraceEntry> {
        self.entries.get(index)
    }

    /// Executed lines in order.
    pub fn lines(&self) -> Vec<usize> {
        self.entries.iter().map(|e| e.line).collect()
    }

    /// Entries executed at `line`.
    pub fn at_line(&self, line: usize) -> Vec<&TraceEntry> {
        self.entries.iter().filter(|e| e.line == line).collect()
    }
}

/// Debugger state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Debugger {
    breakpoints: BTreeMap<usize, Breakpoint>,
    step: StepMode,
    /// Depth at which the current step was requested.
    step_depth: usize,
    stack: Vec<StackFrame>,
    paused: Option<Pause>,
    pause_requested: bool,
    stopped: bool,
}

impl Debugger {
    pub fn new() -> Self {
        Self::default()
    }

    // -- breakpoints --------------------------------------------------------

    /// Adds or replaces the breakpoint at `line`.
    pub fn set_breakpoint(&mut self, line: usize, condition: Option<String>) {
        self.breakpoints.insert(
            line,
            Breakpoint {
                line,
                enabled: true,
                condition,
            },
        );
    }

    pub fn remove_breakpoint(&mut self, line: usize) -> bool {
        self.breakpoints.remove(&line).is_some()
    }

    pub fn clear_breakpoints(&mut self) {
        self.breakpoints.clear();
    }

    pub fn breakpoint(&self, line: usize) -> Option<&Breakpoint> {
        self.breakpoints.get(&line)
    }

    pub fn breakpoints(&self) -> impl Iterator<Item = &Breakpoint> {
        self.breakpoints.values()
    }

    pub fn set_breakpoint_enabled(&mut self, line: usize, enabled: bool) -> bool {
        match self.breakpoints.get_mut(&line) {
            Some(breakpoint) => {
                breakpoint.enabled = enabled;
                true
            }
            None => false,
        }
    }

    // -- call stack ---------------------------------------------------------

    /// Reports entering a routine (or the module body with `None`).
    pub fn enter_routine(&mut self, routine: Option<&str>, line: usize) {
        let depth = self.stack.len();
        self.stack.push(StackFrame {
            routine: routine.map(str::to_string),
            line,
            depth,
        });
    }

    /// Reports leaving the innermost routine.
    pub fn leave_routine(&mut self) -> Option<StackFrame> {
        self.stack.pop()
    }

    pub fn set_line(&mut self, line: usize) {
        if let Some(frame) = self.stack.last_mut() {
            frame.line = line;
        }
    }

    pub fn stack(&self) -> &[StackFrame] {
        &self.stack
    }

    pub fn depth(&self) -> usize {
        self.stack.len().saturating_sub(1)
    }

    pub fn position(&self) -> DebugPosition {
        match self.stack.last() {
            Some(frame) => DebugPosition {
                routine: frame.routine.clone(),
                line: frame.line,
                depth: frame.depth,
            },
            None => DebugPosition {
                routine: None,
                line: 0,
                depth: 0,
            },
        }
    }

    // -- commands -----------------------------------------------------------

    pub fn step_mode(&self) -> StepMode {
        self.step
    }

    pub fn command(&mut self, command: DebugCommand) {
        match command {
            DebugCommand::Continue => {
                self.step = StepMode::Continue;
                self.paused = None;
            }
            DebugCommand::StepInto => self.begin_step(StepMode::StepInto),
            DebugCommand::StepOver => self.begin_step(StepMode::StepOver),
            DebugCommand::StepOut => self.begin_step(StepMode::StepOut),
            DebugCommand::Pause => {
                self.pause_requested = true;
                self.paused = None;
            }
            DebugCommand::Stop => {
                self.stopped = true;
                self.step = StepMode::Continue;
                self.paused = None;
            }
        }
    }

    fn begin_step(&mut self, mode: StepMode) {
        self.step = mode;
        self.step_depth = self.depth();
        self.paused = None;
    }

    pub fn resume(&mut self) {
        self.command(DebugCommand::Continue);
    }

    pub fn paused(&self) -> Option<&Pause> {
        self.paused.as_ref()
    }

    pub fn is_paused(&self) -> bool {
        self.paused.is_some()
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    // -- execution hook -----------------------------------------------------

    /// Called before executing a statement; returns `true` when execution
    /// must pause. `condition` evaluates a breakpoint's condition text
    /// against the current variables.
    pub fn on_statement(
        &mut self,
        line: usize,
        mut condition: impl FnMut(&str) -> bool,
    ) -> bool {
        if self.stopped {
            return true;
        }
        if self.paused.is_some() {
            return true;
        }
        self.set_line(line);

        let breakpoint_reason = self.breakpoints.get(&line).and_then(|breakpoint| {
            if !breakpoint.enabled {
                return None;
            }
            match &breakpoint.condition {
                Some(text) if !condition(text) => None,
                text => Some(PauseReason::Breakpoint {
                    line,
                    condition: text.clone(),
                }),
            }
        });

        let step_reason = match self.step {
            StepMode::Continue => false,
            StepMode::StepInto => true,
            StepMode::StepOver => self.depth() <= self.step_depth,
            StepMode::StepOut => self.depth() < self.step_depth,
        };

        let reason = if self.pause_requested {
            self.pause_requested = false;
            Some(PauseReason::PauseRequest)
        } else {
            breakpoint_reason.or(if step_reason { Some(PauseReason::Step) } else { None })
        };

        match reason {
            Some(reason) => {
                self.paused = Some(Pause {
                    reason,
                    position: self.position(),
                    stack: self.stack.clone(),
                });
                self.step = StepMode::Continue;
                true
            }
            None => false,
        }
    }
}

// ---------------------------------------------------------------------------
// Breakpoint set (UI-independent model of the debugger's source breakpoints)
// ---------------------------------------------------------------------------

/// Source breakpoints keyed by 1-based line number.
///
/// Used by the Configurator debugger panel as the editable model behind the
/// breakpoint text field (`3, 5: А > 1`): toggling a line in the UI updates
/// this set, and [`BreakpointSet::entries`] is handed to
/// [`super::debug_session::DebugSession::spawn`].
///
/// Modeled semantics: a condition is the trimmed text after the first `:`;
/// entries are separated by `,`, `;` or a newline; an entry without `:` that
/// consists only of whitespace-separated positive integers is accepted as a
/// list of lines (`"3 5"`). Later entries for the same line replace earlier
/// ones.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BreakpointSet {
    lines: BTreeMap<usize, Option<String>>,
}

impl BreakpointSet {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds the breakpoint at `line` (replacing an existing one).
    pub fn set(&mut self, line: usize, condition: Option<String>) {
        if line > 0 {
            let condition = condition
                .map(|text| text.trim().to_string())
                .filter(|text| !text.is_empty());
            self.lines.insert(line, condition);
        }
    }

    /// Toggles the breakpoint at `line`; returns `true` when it is now set.
    pub fn toggle(&mut self, line: usize) -> bool {
        if self.lines.remove(&line).is_some() {
            false
        } else {
            self.set(line, None);
            true
        }
    }

    pub fn remove(&mut self, line: usize) -> bool {
        self.lines.remove(&line).is_some()
    }

    pub fn clear(&mut self) {
        self.lines.clear();
    }

    pub fn contains(&self, line: usize) -> bool {
        self.lines.contains_key(&line)
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn condition(&self, line: usize) -> Option<&str> {
        self.lines.get(&line).and_then(|c| c.as_deref())
    }

    /// Sorted line numbers of the active breakpoints.
    pub fn line_numbers(&self) -> Vec<usize> {
        self.lines.keys().copied().collect()
    }

    /// Sorted `(line, condition)` entries for [`super::debug_session::DebugSession::spawn`].
    pub fn entries(&self) -> Vec<(usize, Option<String>)> {
        self.lines
            .iter()
            .map(|(line, condition)| (*line, condition.clone()))
            .collect()
    }

    /// Parses the breakpoint text field. See the type docs for the syntax.
    pub fn from_text(text: &str) -> Result<Self, String> {
        let mut set = BreakpointSet::new();
        for chunk in text.split([';', ',', '\n', '\r']) {
            let entry = chunk.trim();
            if entry.is_empty() {
                continue;
            }
            if let Some((line_part, condition)) = entry.split_once(':') {
                let line = parse_breakpoint_line(line_part.trim())
                    .ok_or_else(|| format!("Некорректный номер строки в точке останова: «{}»", entry))?;
                if line == 0 {
                    return Err(format!(
                        "Номер строки точки останова должен быть положительным: «{}»",
                        entry
                    ));
                }
                set.set(line, Some(condition.to_string()));
            } else {
                let tokens: Vec<&str> = entry.split_whitespace().collect();
                if tokens.is_empty() {
                    continue;
                }
                if tokens.len() == 1 {
                    let line = tokens[0].parse::<usize>().map_err(|_| {
                        format!("Некорректный номер строки в точке останова: «{}»", entry)
                    })?;
                    if line == 0 {
                        return Err(format!(
                            "Номер строки точки останова должен быть положительным: «{}»",
                            entry
                        ));
                    }
                    set.set(line, None);
                } else if tokens.iter().all(|t| t.chars().all(|c| c.is_ascii_digit())) {
                    for token in tokens {
                        let line = token.parse::<usize>().map_err(|_| {
                            format!("Некорректный номер строки в точке останова: «{}»", entry)
                        })?;
                        if line == 0 {
                            return Err(format!(
                                "Номер строки точки останова должен быть положительным: «{}»",
                                entry
                            ));
                        }
                        set.set(line, None);
                    }
                } else {
                    return Err(format!(
                        "Некорректная точка останова: «{}» (ожидается строка или строка: условие)",
                        entry
                    ));
                }
            }
        }
        Ok(set)
    }

    /// Serializes the set back to the breakpoint text field syntax.
    pub fn to_text(&self) -> String {
        self.lines
            .iter()
            .map(|(line, condition)| match condition {
                Some(condition) => format!("{}: {}", line, condition),
                None => line.to_string(),
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn parse_breakpoint_line(text: &str) -> Option<usize> {
    text.trim().parse::<usize>().ok()
}

// ---------------------------------------------------------------------------
// Trace navigation and formatting helpers
// ---------------------------------------------------------------------------

/// Name of a routine for display; the module body has no routine.
pub fn trace_routine_label(routine: Option<&str>) -> &str {
    match routine {
        Some(name) if !name.trim().is_empty() => name,
        _ => "<модуль>",
    }
}

/// One-line description of a recorded statement.
pub fn format_trace_entry(entry: &TraceEntry) -> String {
    format!(
        "строка {} · {} · глубина {}",
        entry.line,
        trace_routine_label(entry.routine.as_deref()),
        entry.depth
    )
}

/// Formatted locals of a trace entry, sorted case-insensitively by name.
pub fn format_trace_locals(entry: &TraceEntry) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = entry
        .locals
        .iter()
        .map(|(name, value)| (name.clone(), value.to_1c_string()))
        .collect();
    out.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()).then(a.0.cmp(&b.0)));
    out
}

/// Cursor over a recorded [`DebugTrace`] for post-mortem step forward/back.
///
/// This is the model behind the debugger panel's trace viewer (built by
/// running a module with `lang::trace_module`): the cursor never leaves the
/// trace bounds and reports whether a step actually moved.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TraceCursor {
    index: usize,
}

impl TraceCursor {
    pub fn new() -> Self {
        Self::default()
    }

    /// 0-based index of the current entry.
    pub fn index(&self) -> usize {
        self.index
    }

    /// Current entry, or `None` for an empty trace.
    pub fn current<'a>(&self, trace: &'a DebugTrace) -> Option<&'a TraceEntry> {
        trace.entries.get(self.index)
    }

    /// Moves to the next recorded statement; `false` at the end/empty trace.
    pub fn step_forward(&mut self, trace: &DebugTrace) -> bool {
        if self.index + 1 < trace.entries.len() {
            self.index += 1;
            true
        } else {
            false
        }
    }

    /// Moves to the previous recorded statement; `false` at the start/empty.
    pub fn step_backward(&mut self, trace: &DebugTrace) -> bool {
        if self.index > 0 && self.index < trace.entries.len() {
            self.index -= 1;
            true
        } else {
            false
        }
    }

    /// Jumps to `index` (clamped to the last entry for a non-empty trace);
    /// returns `true` when the position changed.
    pub fn seek(&mut self, trace: &DebugTrace, index: usize) -> bool {
        let target = if trace.entries.is_empty() {
            0
        } else {
            index.min(trace.entries.len() - 1)
        };
        let changed = target != self.index;
        self.index = target;
        changed
    }

    /// Human position label (`"шаг 2 из 5"`); `"трасса пуста"` when empty.
    pub fn position_text(&self, trace: &DebugTrace) -> String {
        if trace.entries.is_empty() {
            "трасса пуста".to_string()
        } else {
            format!("шаг {} из {}", self.index + 1, trace.entries.len())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breakpoint_set_to_text_roundtrip_and_toggle() {
        let mut set = BreakpointSet::new();
        assert!(set.toggle(3));
        assert!(set.contains(3));
        assert!(!set.toggle(3));
        assert!(!set.contains(3));

        let parsed = BreakpointSet::from_text("5: А > 1, 2; 5: Б = 2\n4 7").unwrap();
        assert_eq!(parsed.line_numbers(), vec![2, 4, 5, 7]);
        assert_eq!(parsed.condition(5), Some("Б = 2"));
        assert_eq!(parsed.condition(2), None);
        assert_eq!(parsed.to_text(), "2, 4, 5: Б = 2, 7");
        // Empty text yields an empty set.
        assert!(BreakpointSet::from_text("  , ;\n").unwrap().is_empty());
        // Errors are explicit.
        assert!(BreakpointSet::from_text("abc").is_err());
        assert!(BreakpointSet::from_text("0").is_err());
        assert!(BreakpointSet::from_text("3: ").unwrap().contains(3));
        assert_eq!(
            BreakpointSet::from_text("3: ").unwrap().condition(3),
            None
        );
        // `set` ignores line 0 and empty conditions normalize to None.
        set.set(0, None);
        assert!(set.is_empty());
        set.set(9, Some("   ".into()));
        assert_eq!(set.entries(), vec![(9, None)]);
        set.remove(9);
        assert!(set.is_empty());
        set.set(1, None);
        set.set(2, None);
        set.clear();
        assert_eq!(set.len(), 0);
        assert!(!set.remove(1));
        assert_eq!(set.line_numbers(), Vec::<usize>::new());
        assert_eq!(set.condition(1), None);
    }

    #[test]
    fn trace_cursor_steps_and_clamps() {
        let trace = DebugTrace {
            entries: vec![
                TraceEntry {
                    line: 1,
                    routine: None,
                    depth: 0,
                    locals: BTreeMap::new(),
                },
                TraceEntry {
                    line: 5,
                    routine: Some("Проц".into()),
                    depth: 1,
                    locals: BTreeMap::from([("а".to_string(), Value::Number(2.0))]),
                },
            ],
        };
        let mut cursor = TraceCursor::new();
        assert_eq!(cursor.index(), 0);
        assert_eq!(cursor.position_text(&trace), "шаг 1 из 2");
        assert_eq!(cursor.current(&trace).unwrap().line, 1);
        assert!(!cursor.step_backward(&trace));
        assert!(cursor.step_forward(&trace));
        assert_eq!(cursor.index(), 1);
        assert_eq!(cursor.position_text(&trace), "шаг 2 из 2");
        assert!(!cursor.step_forward(&trace));
        assert_eq!(cursor.current(&trace).unwrap().line, 5);
        let entry = cursor.current(&trace).unwrap().clone();
        assert_eq!(format_trace_entry(&entry), "строка 5 · Проц · глубина 1");
        assert_eq!(
            format_trace_locals(&entry),
            vec![("а".to_string(), "2".to_string())]
        );
        assert!(cursor.seek(&trace, 0));
        assert!(!cursor.seek(&trace, 0));
        assert!(cursor.seek(&trace, 99));
        assert_eq!(cursor.index(), 1);
        assert!(cursor.step_backward(&trace));

        let empty = DebugTrace::default();
        let mut empty_cursor = TraceCursor::new();
        assert!(empty_cursor.current(&empty).is_none());
        assert!(!empty_cursor.step_forward(&empty));
        assert!(!empty_cursor.step_backward(&empty));
        assert!(!empty_cursor.seek(&empty, 5));
        assert_eq!(empty_cursor.position_text(&empty), "трасса пуста");
        assert_eq!(trace_routine_label(None), "<модуль>");
    }

    #[test]
    fn breakpoints_pause_and_resume() {
        let mut debugger = Debugger::new();
        debugger.set_breakpoint(3, None);
        debugger.enter_routine(Some("Тест"), 1);

        assert!(debugger.on_statement(1, |_| true) == false);
        assert!(debugger.on_statement(3, |_| true));
        assert!(debugger.is_paused());
        let pause = debugger.paused().unwrap();
        assert_eq!(pause.reason, PauseReason::Breakpoint { line: 3, condition: None });
        assert_eq!(pause.position.line, 3);

        // While paused nothing advances.
        assert!(debugger.on_statement(4, |_| true));
        debugger.resume();
        assert!(!debugger.is_paused());
        assert!(!debugger.on_statement(4, |_| true));

        debugger.set_breakpoint_enabled(3, false);
        assert!(!debugger.on_statement(3, |_| true));
        debugger.clear_breakpoints();
        assert_eq!(debugger.breakpoints().count(), 0);
    }

    #[test]
    fn conditional_breakpoints_pause_only_when_true() {
        let mut debugger = Debugger::new();
        debugger.set_breakpoint(2, Some("Сумма > 10".into()));
        debugger.enter_routine(None, 1);
        assert!(!debugger.on_statement(2, |_| false));
        assert!(debugger.on_statement(2, |_| true));
        match &debugger.paused().unwrap().reason {
            PauseReason::Breakpoint { line, condition } => {
                assert_eq!(*line, 2);
                assert_eq!(condition.as_deref(), Some("Сумма > 10"));
            }
            other => panic!("unexpected reason: {:?}", other),
        }
    }

    #[test]
    fn step_into_enters_called_routine() {
        let mut debugger = Debugger::new();
        debugger.enter_routine(Some("Модуль"), 1);
        debugger.command(DebugCommand::StepInto);
        assert!(debugger.on_statement(2, |_| true));

        debugger.enter_routine(Some("Функция"), 10);
        debugger.resume();
        debugger.command(DebugCommand::StepInto);
        assert!(debugger.on_statement(11, |_| true));
        assert_eq!(debugger.position().routine.as_deref(), Some("Функция"));
    }

    #[test]
    fn step_over_skips_deeper_frames() {
        let mut debugger = Debugger::new();
        debugger.enter_routine(Some("Модуль"), 1);
        debugger.command(DebugCommand::StepOver);
        assert!(debugger.on_statement(2, |_| true));

        debugger.resume();
        debugger.command(DebugCommand::StepOver);
        debugger.enter_routine(Some("Функция"), 10);
        // Statements inside the called routine do not stop StepOver.
        assert!(!debugger.on_statement(11, |_| true));
        assert!(!debugger.on_statement(12, |_| true));
        debugger.leave_routine();
        // Back in the caller: the next statement stops.
        assert!(debugger.on_statement(3, |_| true));
    }

    #[test]
    fn step_out_stops_in_caller() {
        let mut debugger = Debugger::new();
        debugger.enter_routine(Some("Модуль"), 1);
        debugger.enter_routine(Some("Функция"), 10);
        debugger.command(DebugCommand::StepOut);
        assert!(!debugger.on_statement(11, |_| true));
        debugger.leave_routine();
        assert!(debugger.on_statement(2, |_| true));
    }

    #[test]
    fn pause_command_and_stack_snapshot() {
        let mut debugger = Debugger::new();
        debugger.enter_routine(Some("Модуль"), 1);
        debugger.enter_routine(Some("Вложенная"), 5);
        assert_eq!(debugger.depth(), 1);
        assert_eq!(debugger.position().routine.as_deref(), Some("Вложенная"));

        debugger.command(DebugCommand::Pause);
        assert!(debugger.on_statement(6, |_| true));
        let pause = debugger.paused().unwrap();
        assert_eq!(pause.reason, PauseReason::PauseRequest);
        assert_eq!(pause.stack.len(), 2);
        assert_eq!(pause.stack[0].routine.as_deref(), Some("Модуль"));
        assert_eq!(pause.stack[1].depth, 1);

        debugger.command(DebugCommand::Stop);
        assert!(debugger.is_stopped());
        assert!(debugger.on_statement(7, |_| true));
    }
}
