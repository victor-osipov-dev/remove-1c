//! Threaded interactive debug session used by the GUI debugger panel.
//!
//! The interpreter runs on a worker thread. Whenever the attached
//! [`Debugger`] pauses, the worker sends a [`DebugEvent::Paused`] snapshot and
//! blocks until the UI sends a [`DebugCommand`] over the channel.

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::debug::{
    trace_routine_label, DebugCommand, Debugger, Pause, PauseReason, StackFrame,
};
use super::interp::{Interp, RunResult};
use super::parse_module;
use crate::core::Value;

/// Event sent from the interpreter thread to the debugger UI.
#[derive(Debug)]
pub enum DebugEvent {
    Paused {
        pause: Pause,
        locals: HashMap<String, Value>,
    },
    Finished(Result<RunResult, String>),
}

/// Handle to a running worker interpreter.
pub struct DebugSession {
    events: Receiver<DebugEvent>,
    commands: Sender<DebugCommand>,
}

impl DebugSession {
    /// Spawns `source` with breakpoints `(line, optional condition)`.
    pub fn spawn(
        source: &str,
        breakpoints: Vec<(usize, Option<String>)>,
    ) -> Result<DebugSession, String> {
        let module = parse_module(source)?;
        let (command_tx, command_rx) = mpsc::channel::<DebugCommand>();
        let (event_tx, event_rx) = mpsc::channel::<DebugEvent>();
        std::thread::spawn(move || {
            let mut debugger = Debugger::new();
            for (line, condition) in breakpoints {
                debugger.set_breakpoint(line, condition);
            }
            let mut interp = Interp::new();
            interp.set_debugger(debugger);
            let hook_events = event_tx.clone();
            interp.set_debug_hook(move |debugger, locals| {
                let Some(pause) = debugger.paused().cloned() else {
                    return;
                };
                if hook_events
                    .send(DebugEvent::Paused {
                        pause,
                        locals: locals.clone(),
                    })
                    .is_err()
                {
                    debugger.command(DebugCommand::Stop);
                    return;
                }
                if let Ok(command) = command_rx.recv() {
                    debugger.command(command);
                } else {
                    debugger.command(DebugCommand::Stop);
                }
            });
            let result = interp
                .run(&module)
                .map(|_| interp.into_result())
                .map_err(|e| e.to_string());
            let _ = event_tx.send(DebugEvent::Finished(result));
        });
        Ok(DebugSession {
            events: event_rx,
            commands: command_tx,
        })
    }

    /// Non-blocking poll for the next event.
    pub fn try_recv(&self) -> Option<DebugEvent> {
        self.events.try_recv().ok()
    }

    /// Waits up to `timeout` for the next event (useful in headless tests).
    pub fn recv_timeout(&self, timeout: Duration) -> Option<DebugEvent> {
        match self.events.recv_timeout(timeout) {
            Ok(event) => Some(event),
            Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => None,
        }
    }

    /// Sends a debugger command to the paused worker.
    pub fn send_command(&self, command: DebugCommand) -> bool {
        self.commands.send(command).is_ok()
    }
}

/// Human-readable pause reason for the debugger panel status line.
pub fn format_pause_reason(reason: &PauseReason) -> String {
    match reason {
        PauseReason::Breakpoint { line, condition } => match condition {
            Some(condition) if !condition.trim().is_empty() => {
                format!("Точка останова (строка {}: {})", line, condition)
            }
            _ => format!("Точка останова (строка {})", line),
        },
        PauseReason::Step => "Шаг".to_string(),
        PauseReason::PauseRequest => "Пауза по запросу".to_string(),
    }
}

/// Stack frames from outermost to innermost, one display line per frame.
pub fn format_stack_frames(stack: &[StackFrame]) -> Vec<String> {
    stack
        .iter()
        .map(|frame| {
            format!(
                "{}:{} (глубина {})",
                trace_routine_label(frame.routine.as_deref()),
                frame.line,
                frame.depth
            )
        })
        .collect()
}

/// Locals of a pause snapshot as `(name, 1C string)` sorted case-insensitively.
pub fn format_locals(locals: &HashMap<String, Value>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = locals
        .iter()
        .map(|(name, value)| (name.clone(), value.to_1c_string()))
        .collect();
    out.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()).then(a.0.cmp(&b.0)));
    out
}

/// Thread-safe, cloneable handle to a [`DebugSession`].
///
/// The Configurator stores UI state in egui temp memory, which requires
/// `Clone + Send + Sync`; `DebugSession` itself owns a non-`Sync` channel
/// receiver, so the panel keeps it behind `Arc<Mutex<..>>` through this
/// wrapper. All methods lock briefly, so polling and sending commands behave
/// exactly like [`DebugSession`].
#[derive(Clone)]
pub struct SharedDebugSession {
    inner: Arc<Mutex<DebugSession>>,
}

impl SharedDebugSession {
    pub fn spawn(
        source: &str,
        breakpoints: Vec<(usize, Option<String>)>,
    ) -> Result<SharedDebugSession, String> {
        let session = DebugSession::spawn(source, breakpoints)?;
        Ok(SharedDebugSession {
            inner: Arc::new(Mutex::new(session)),
        })
    }

    pub fn try_recv(&self) -> Option<DebugEvent> {
        self.inner.lock().ok()?.try_recv()
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Option<DebugEvent> {
        self.inner.lock().ok()?.recv_timeout(timeout)
    }

    pub fn send_command(&self, command: DebugCommand) -> bool {
        self.inner
            .lock()
            .map(|session| session.send_command(command))
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_pauses_on_breakpoint_and_steps() {
        let source = "Перем А;\r\nА = 1;\r\nА = А + 1;\r\nА = А + 1;\r\n";
        let session = DebugSession::spawn(source, vec![(3, None)]).unwrap();
        match session.recv_timeout(Duration::from_secs(2)).expect("pause") {
            DebugEvent::Paused { pause, locals } => {
                assert_eq!(pause.position.line, 3);
                assert_eq!(locals.get("а").or_else(|| locals.get("А")), Some(&Value::Number(1.0)));
            }
            other => panic!("unexpected event: {:?}", other),
        }
        assert!(session.send_command(DebugCommand::StepInto));
        match session.recv_timeout(Duration::from_secs(2)).expect("step") {
            DebugEvent::Paused { pause, .. } => assert_eq!(pause.position.line, 4),
            other => panic!("unexpected event: {:?}", other),
        }
        assert!(session.send_command(DebugCommand::Continue));
        match session.recv_timeout(Duration::from_secs(2)).expect("finish") {
            DebugEvent::Finished(result) => assert!(result.is_ok()),
            other => panic!("unexpected event: {:?}", other),
        }
    }

    #[test]
    fn session_reports_stack_locals_and_step_out_for_synthetic_module() {
        let source = "А = 1;\n\
Функция Удвоить(З)\n\
\tРезультат = З * 2;\n\
\tЗ = З + 1;\n\
\tВозврат Результат;\n\
КонецФункции\n\
Б = Удвоить(А);\n\
В = Б + 1;\n";
        let session = SharedDebugSession::spawn(source, vec![(3, None)]).unwrap();
        let (pause, locals) = match session.recv_timeout(Duration::from_secs(2)).expect("pause") {
            DebugEvent::Paused { pause, locals } => (pause, locals),
            other => panic!("unexpected event: {:?}", other),
        };
        assert_eq!(pause.position.line, 3);
        assert_eq!(pause.position.routine.as_deref(), Some("Удвоить"));
        assert_eq!(pause.position.depth, 1);
        assert_eq!(
            format_pause_reason(&pause.reason),
            "Точка останова (строка 3)"
        );
        let stack = format_stack_frames(&pause.stack);
        assert_eq!(stack.len(), 2);
        assert!(stack[0].starts_with("<модуль>:7"), "{:?}", stack);
        assert!(stack[1].starts_with("Удвоить:3"), "{:?}", stack);
        let locals = format_locals(&locals);
        assert!(
            locals.iter().any(|(name, value)| name == "з" && value == "1"),
            "{:?}",
            locals
        );

        // Step out returns to the caller's next statement.
        assert!(session.send_command(DebugCommand::StepOut));
        match session.recv_timeout(Duration::from_secs(2)).expect("step out") {
            DebugEvent::Paused { pause, .. } => {
                assert_eq!(pause.position.line, 8);
                assert_eq!(pause.reason, PauseReason::Step);
                assert_eq!(pause.position.routine, None);
                assert_eq!(pause.stack.len(), 1);
            }
            other => panic!("unexpected event: {:?}", other),
        }
        assert!(session.send_command(DebugCommand::Continue));
        match session.recv_timeout(Duration::from_secs(2)).expect("finish") {
            DebugEvent::Finished(result) => {
                let run = result.expect("run ok");
                assert_eq!(
                    run.globals.get("в"),
                    Some(&Value::Number(3.0)),
                    "globals: {:?}",
                    run.globals
                );
            }
            other => panic!("unexpected event: {:?}", other),
        }
        assert!(!session.send_command(DebugCommand::Continue));
        assert!(session.try_recv().is_none());
    }

    #[test]
    fn pause_reason_formatting_covers_conditions_and_requests() {
        assert_eq!(
            format_pause_reason(&PauseReason::Breakpoint {
                line: 4,
                condition: Some("А > 1".into()),
            }),
            "Точка останова (строка 4: А > 1)"
        );
        assert_eq!(
            format_pause_reason(&PauseReason::Breakpoint {
                line: 4,
                condition: Some("  ".into()),
            }),
            "Точка останова (строка 4)"
        );
        assert_eq!(format_pause_reason(&PauseReason::Step), "Шаг");
        assert_eq!(
            format_pause_reason(&PauseReason::PauseRequest),
            "Пауза по запросу"
        );
        let stack = vec![
            StackFrame {
                routine: None,
                line: 1,
                depth: 0,
            },
            StackFrame {
                routine: Some("Проц".into()),
                line: 7,
                depth: 1,
            },
        ];
        assert_eq!(
            format_stack_frames(&stack),
            vec!["<модуль>:1 (глубина 0)", "Проц:7 (глубина 1)"]
        );
        let locals = HashMap::from([
            ("б".to_string(), Value::String("текст".into())),
            ("а".to_string(), Value::Bool(true)),
        ]);
        assert_eq!(
            format_locals(&locals),
            vec![
                ("а".to_string(), "Да".to_string()),
                ("б".to_string(), "текст".to_string()),
            ]
        );
    }
}
