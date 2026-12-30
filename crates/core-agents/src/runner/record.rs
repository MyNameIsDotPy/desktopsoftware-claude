// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Writing a run into the [`AgentStore`]: the run row, its messages, its
//! session id and its final state.
//!
//! What is stored from each [`RunEvent`]:
//!
//! - `Started { session_ref }`: the run's session id (to resume later);
//! - `AssistantText`: an assistant message;
//! - `Error`: a system message (and the run ends Failed unless it was
//!   cancelled);
//! - `ToolCall`, `ToolResult`, `Thinking`, `Finished`: nothing. Tool calls
//!   reach the app through its MCP server, which records each one in
//!   `tool_calls` with its full arguments and outcome; storing the
//!   runner's own summary as well would show every call twice.

use std::time::Duration;

use super::{ExitOutcome, RunEvent, RunExit, RunHandle};
use crate::ids::RunId;
use crate::store::{AgentStore, StoreError};
use crate::store::{MessageRole, NewRun, RunState};

/// Writes one run's events into the store.
#[derive(Debug)]
pub struct RunRecorder<'a> {
    store: &'a AgentStore,
    run_id: RunId,
}

impl<'a> RunRecorder<'a> {
    /// Stores `run` (state Running) and its prompt as the first message.
    pub fn start(store: &'a AgentStore, run: &NewRun) -> Result<Self, StoreError> {
        store.insert_run(run)?;
        store.append_message(&run.id, MessageRole::User, &run.prompt, run.started_ms)?;
        Ok(Self {
            store,
            run_id: run.id.clone(),
        })
    }

    /// Stores what `event` says (see the module documentation).
    pub fn record(&mut self, event: &RunEvent, at_ms: i64) -> Result<(), StoreError> {
        match event {
            RunEvent::Started {
                session_ref: Some(session),
            } if !session.is_empty() => self.store.set_run_session(&self.run_id, session),
            RunEvent::AssistantText { text } if !text.is_empty() => self
                .store
                .append_message(&self.run_id, MessageRole::Assistant, text, at_ms)
                .map(drop),
            RunEvent::Error { message } => self
                .store
                .append_message(&self.run_id, MessageRole::System, message, at_ms)
                .map(drop),
            _ => Ok(()),
        }
    }

    /// Sets the final state from how the run ended; returns it.
    pub fn finish(self, exit: &RunExit, at_ms: i64) -> Result<RunState, StoreError> {
        let state = state_of(&exit.outcome);
        self.store.set_run_state(&self.run_id, state, at_ms)?;
        Ok(state)
    }
}

/// The stored state of a run that ended so.
pub fn state_of(outcome: &ExitOutcome) -> RunState {
    match outcome {
        ExitOutcome::Completed => RunState::Finished,
        ExitOutcome::Cancelled => RunState::Cancelled,
        ExitOutcome::TimedOut { .. } | ExitOutcome::Failed { .. } => RunState::Failed,
    }
}

/// Stores `run`, then every event of `handle` as it comes (each also given
/// to `on_event`, e.g. for the UI), then the final state. `wait` bounds
/// the wait for the end after the last event; `now_ms` is the clock.
///
/// If the store fails, the run is stopped and the error returned; the run
/// row stays Running, which the app marks Failed at its next start.
pub fn drain_into_store(
    store: &AgentStore,
    run: &NewRun,
    mut handle: Box<dyn RunHandle>,
    wait: Duration,
    mut now_ms: impl FnMut() -> i64,
    mut on_event: impl FnMut(&RunEvent),
) -> Result<(RunState, RunExit), StoreError> {
    let mut recorder = match RunRecorder::start(store, run) {
        Ok(recorder) => recorder,
        Err(err) => {
            handle.cancel();
            let _ = handle.wait(Duration::from_secs(10));
            return Err(err);
        }
    };
    while let Some(event) = handle.events() {
        on_event(&event);
        if let Err(err) = recorder.record(&event, now_ms()) {
            handle.cancel();
            let _ = handle.wait(Duration::from_secs(10));
            return Err(err);
        }
    }
    let exit = handle.wait(wait);
    let state = recorder.finish(&exit, now_ms())?;
    Ok((state, exit))
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::path::PathBuf;

    use super::*;
    use crate::runner::Canceller;
    use crate::tool::RunnerKind;

    /// A run that replays scripted events and ends with `exit`.
    struct Scripted {
        events: VecDeque<RunEvent>,
        exit: RunExit,
        cancel: Canceller,
    }

    impl RunHandle for Scripted {
        fn events(&mut self) -> Option<RunEvent> {
            if self.cancel.is_cancelled() {
                return None;
            }
            self.events.pop_front()
        }
        fn cancel(&self) {
            self.cancel.cancel();
        }
        fn canceller(&self) -> Canceller {
            self.cancel.clone()
        }
        fn wait(self: Box<Self>, _timeout: Duration) -> RunExit {
            self.exit
        }
    }

    fn new_run() -> NewRun {
        NewRun {
            id: RunId::new(),
            runner: RunnerKind::OpenCode,
            started_by: "user".into(),
            title: "Sort Downloads".into(),
            prompt: "Sort my Downloads".into(),
            folders: vec![PathBuf::from(r"C:\Users\x\Downloads")],
            model: Some("ollama/qwen".into()),
            started_ms: 1_000,
        }
    }

    fn exit(outcome: ExitOutcome) -> RunExit {
        RunExit {
            outcome,
            code: Some(0),
            stderr_tail: String::new(),
            duration_ms: 5,
        }
    }

    fn drain(events: Vec<RunEvent>, outcome: ExitOutcome) -> (AgentStore, NewRun, RunState) {
        let store = AgentStore::open_in_memory().unwrap();
        let run = new_run();
        let handle = Box::new(Scripted {
            events: events.into(),
            exit: exit(outcome),
            cancel: Canceller::new(),
        });
        let mut clock = 1_000;
        let mut seen = 0;
        let (state, _) = drain_into_store(
            &store,
            &run,
            handle,
            Duration::from_secs(1),
            || {
                clock += 1;
                clock
            },
            |_| seen += 1,
        )
        .unwrap();
        (store, run, state)
    }

    #[test]
    fn a_completed_run_is_stored_with_its_answer_and_session() {
        let (store, run, state) = drain(
            vec![
                RunEvent::Started {
                    session_ref: Some("ses_1".into()),
                },
                RunEvent::Thinking,
                RunEvent::ToolCall {
                    name: "files_list".into(),
                    args_summary: "Downloads".into(),
                },
                RunEvent::ToolResult {
                    name: "files_list".into(),
                    ok: true,
                    summary: "12 entries".into(),
                },
                RunEvent::AssistantText {
                    text: "Done: 12 files.".into(),
                },
                RunEvent::Finished {
                    reason: "stop".into(),
                },
            ],
            ExitOutcome::Completed,
        );
        assert_eq!(state, RunState::Finished);
        let stored = store.get_run(&run.id).unwrap().unwrap();
        assert_eq!(stored.state, RunState::Finished);
        assert_eq!(stored.session_ref.as_deref(), Some("ses_1"));
        assert!(stored.ended_ms.is_some());
        let messages: Vec<(MessageRole, String)> = store
            .list_messages(&run.id)
            .unwrap()
            .into_iter()
            .map(|m| (m.role, m.text))
            .collect();
        assert_eq!(
            messages,
            vec![
                (MessageRole::User, "Sort my Downloads".into()),
                (MessageRole::Assistant, "Done: 12 files.".into()),
            ]
        );
    }

    #[test]
    fn failed_timed_out_and_cancelled_runs() {
        let (store, run, state) = drain(
            vec![RunEvent::Error {
                message: "The runner stopped with exit code 3.".into(),
            }],
            ExitOutcome::Failed {
                message: "The runner stopped with exit code 3.".into(),
            },
        );
        assert_eq!(state, RunState::Failed);
        let messages = store.list_messages(&run.id).unwrap();
        assert_eq!(messages[1].role, MessageRole::System);
        assert_eq!(messages[1].text, "The runner stopped with exit code 3.");

        let (_, _, state) = drain(vec![], ExitOutcome::TimedOut { idle: true });
        assert_eq!(state, RunState::Failed);
        let (store, run, state) = drain(
            vec![RunEvent::Error {
                message: "The run was stopped.".into(),
            }],
            ExitOutcome::Cancelled,
        );
        assert_eq!(state, RunState::Cancelled);
        assert_eq!(
            store.get_run(&run.id).unwrap().unwrap().state,
            RunState::Cancelled
        );
    }

    #[test]
    fn a_store_error_stops_the_run() {
        let store = AgentStore::open_in_memory().unwrap();
        let run = new_run();
        store.insert_run(&run).unwrap(); // the same id again fails
        let cancel = Canceller::new();
        let handle = Box::new(Scripted {
            events: vec![RunEvent::Thinking].into(),
            exit: exit(ExitOutcome::Completed),
            cancel: cancel.clone(),
        });
        let result = drain_into_store(&store, &run, handle, Duration::from_secs(1), || 0, |_| {});
        assert!(result.is_err());
        assert!(cancel.is_cancelled());
    }
}
