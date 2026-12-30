// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! [`OllamaRunner`]: the [`Runner`] for the app's own Ollama loop. There
//! is no process: [`Runner::start`] runs the [tool loop](super::tool_loop)
//! on a worker thread and returns a [`RunHandle`] fed by a channel.
//!
//! The run needs a model (`RunRequest::model`) whose `/api/show`
//! capabilities include `tools`. `mcp_url`, `mcp_token` and `extra_env` of
//! the request aren't used: tool calls go straight to the engine, in
//! process, with the run as their source.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::client::OllamaClient;
use super::error::{OllamaError, cut};
use super::tool_loop::{LoopEnd, LoopInput, LoopSettings, run_loop};
use crate::engine::Engine;
use crate::runner::{
    Availability, Canceller, ExitOutcome, ProcessRunner, RunEvent, RunExit, RunHandle, RunRequest,
    Runner, RunnerError,
};
use crate::tool::RunnerKind;

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Runs agents against a local Ollama model, through the app's engine.
pub struct OllamaRunner {
    engine: Arc<Engine>,
    client: Arc<OllamaClient>,
    settings: LoopSettings,
}

impl std::fmt::Debug for OllamaRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OllamaRunner")
            .field("client", &self.client)
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

impl OllamaRunner {
    /// A runner whose tool calls go through `engine`, talking to `client`.
    pub fn new(engine: Arc<Engine>, client: Arc<OllamaClient>) -> Self {
        Self {
            engine,
            client,
            settings: LoopSettings::default(),
        }
    }

    /// The same runner with other loop settings.
    pub fn with_settings(mut self, settings: LoopSettings) -> Self {
        self.settings = settings;
        self
    }

    /// The Ollama client (for the model list in Settings).
    pub fn client(&self) -> &Arc<OllamaClient> {
        &self.client
    }
}

/// Why the model can't be used, as a [`RunnerError`].
fn model_error(error: OllamaError) -> RunnerError {
    match error {
        OllamaError::NotRunning(_) | OllamaError::ModelNotFound(_) => {
            RunnerError::Unavailable(error.to_string())
        }
        other => RunnerError::Start(other.to_string()),
    }
}

impl Runner for OllamaRunner {
    fn kind(&self) -> RunnerKind {
        RunnerKind::Ollama
    }

    fn check_available(&self) -> Availability {
        match self.client.tool_models() {
            Ok(models) if models.is_empty() => Availability::Unavailable {
                reason: "Ollama is running, but none of its models can call tools. Pull one \
                         that can (for example qwen3) and try again."
                    .into(),
            },
            Ok(_) => Availability::Ready { version: None },
            Err(error) => Availability::Unavailable {
                reason: error.to_string(),
            },
        }
    }

    fn start(&self, req: RunRequest) -> Result<Box<dyn RunHandle>, RunnerError> {
        let cwd = ProcessRunner::check_cwd(&req.policy, &req.cwd)?;
        let model = req
            .model
            .clone()
            .filter(|m| !m.trim().is_empty())
            .ok_or_else(|| RunnerError::Refused("Pick an Ollama model for this run.".into()))?;
        let details = self.client.show(&model).map_err(model_error)?;
        if !details.supports_tools() {
            return Err(RunnerError::Unavailable(format!(
                "The model \"{}\" can't call tools, so it can't run agents. Pick a model that \
                 can.",
                cut(&model, 200)
            )));
        }

        let (send, events) = channel();
        let cancel = Canceller::new();
        let done: Arc<Done> = Arc::new((Mutex::new(None), Condvar::new()));
        let worker = Worker {
            engine: self.engine.clone(),
            client: self.client.clone(),
            settings: self.settings,
            req,
            cwd,
            model,
            context_length: details.context_length,
            cancel: cancel.0.clone(),
            send,
            done: done.clone(),
        };
        std::thread::Builder::new()
            .name("ollama-run".into())
            .spawn(move || worker.run())
            .map_err(|e| RunnerError::Start(format!("the run's thread could not start ({e}).")))?;
        Ok(Box::new(OllamaHandle {
            events,
            cancel,
            done,
        }))
    }
}

type Done = (Mutex<Option<RunExit>>, Condvar);

/// The worker thread's part of a run.
struct Worker {
    engine: Arc<Engine>,
    client: Arc<OllamaClient>,
    settings: LoopSettings,
    req: RunRequest,
    cwd: std::path::PathBuf,
    model: String,
    context_length: Option<u64>,
    cancel: Arc<AtomicBool>,
    send: Sender<RunEvent>,
    done: Arc<Done>,
}

impl Worker {
    fn run(self) {
        let started = Instant::now();
        // A closed channel only means nobody reads the events any more.
        let send = &self.send;
        let mut emit = |event: RunEvent| {
            let _ = send.send(event);
        };
        emit(RunEvent::Started { session_ref: None });
        let input = LoopInput {
            engine: &self.engine,
            client: &self.client,
            settings: self.settings,
            run_id: self.req.run_id.clone(),
            model: self.model.clone(),
            context_length: self.context_length,
            prompt: self.req.prompt.clone(),
            cwd: self.cwd.clone(),
            policy: self.req.policy.clone(),
            approval_wait: self.req.approval_wait,
            cancel: self.cancel.clone(),
            now_ms,
        };
        let end = run_loop(&input, &mut emit);
        // A stop asked for while the last step finished still counts as one.
        let end = match end {
            LoopEnd::Failed(_) | LoopEnd::TimedOut { .. } if self.cancel.load(Ordering::SeqCst) => {
                LoopEnd::Cancelled
            }
            other => other,
        };
        let (outcome, closing) = match end {
            LoopEnd::Finished(_) => (ExitOutcome::Completed, None),
            LoopEnd::Cancelled => (ExitOutcome::Cancelled, Some("The run was stopped.".into())),
            LoopEnd::TimedOut { idle, message } => (ExitOutcome::TimedOut { idle }, Some(message)),
            LoopEnd::Failed(message) => (
                ExitOutcome::Failed {
                    message: message.clone(),
                },
                Some(message),
            ),
        };
        if let Some(message) = closing {
            emit(RunEvent::Error { message });
        }
        let exit = RunExit {
            outcome,
            code: None,
            stderr_tail: String::new(),
            duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        };
        // The exit is set before the channel closes (when this returns), so
        // `wait` after the last event never waits.
        let (slot, ready) = &*self.done;
        if let Ok(mut slot) = slot.lock() {
            *slot = Some(exit);
        }
        ready.notify_all();
        // Returning drops the sender, which ends `events()`.
    }
}

/// A started Ollama run.
pub struct OllamaHandle {
    events: Receiver<RunEvent>,
    cancel: Canceller,
    done: Arc<Done>,
}

impl OllamaHandle {
    fn exit_within(&self, timeout: Duration) -> Option<RunExit> {
        let (slot, ready) = &*self.done;
        let guard = slot.lock().ok()?;
        let (guard, _) = ready
            .wait_timeout_while(guard, timeout, |exit| exit.is_none())
            .ok()?;
        guard.clone()
    }
}

impl RunHandle for OllamaHandle {
    fn events(&mut self) -> Option<RunEvent> {
        self.events.recv().ok()
    }

    fn cancel(&self) {
        self.cancel.cancel();
    }

    fn canceller(&self) -> Canceller {
        self.cancel.clone()
    }

    fn wait(self: Box<Self>, timeout: Duration) -> RunExit {
        self.exit_within(timeout)
            .or_else(|| {
                self.cancel.cancel();
                self.exit_within(Duration::from_secs(15))
            })
            .unwrap_or_else(|| RunExit {
                outcome: ExitOutcome::Failed {
                    message: "The Ollama run did not stop in time.".into(),
                },
                code: None,
                stderr_tail: String::new(),
                duration_ms: 0,
            })
    }
}

impl Drop for OllamaHandle {
    fn drop(&mut self) {
        // Dropping a handle stops the run, as for a process runner.
        self.cancel.cancel();
    }
}
