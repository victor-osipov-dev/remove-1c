//! Threaded interactive debug session used by the GUI debugger panel.
//!
//! The interpreter runs on a worker thread. Whenever the attached
//! [`Debugger`] pauses, the worker sends a [`DebugEvent::Paused`] snapshot and
//! blocks until the UI sends a [`DebugCommand`] over the channel.

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use super::debug::{DebugCommand, Debugger, Pause};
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
}
