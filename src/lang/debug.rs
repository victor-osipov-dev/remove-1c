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

#[cfg(test)]
mod tests {
    use super::*;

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
