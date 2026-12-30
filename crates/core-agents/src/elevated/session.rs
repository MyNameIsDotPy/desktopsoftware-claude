// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The app's side of a session, over any connected byte stream: the
//! handshake ([`PipeSession::start`]) and the [`ElevatedSession`] the
//! executor uses. The Windows pipe and the helper's launch are in
//! [`super::pipe`]; this part is tested over in-memory streams.

use std::collections::BTreeSet;
use std::io::{Read, Write};

use super::protocol::{Frame, FrameError, PROTOCOL_VERSION, read_frame, write_frame};
use super::verify::to_hex;
use crate::error::ToolError;
use crate::exec::ElevatedSession;
use crate::plan::{Plan, Step};

/// The message when the helper went away in the middle of a session.
pub const HELPER_GONE: &str =
    "The elevated helper stopped, so the rest of this plan does not run with administrator rights.";

/// A session with a helper that accepted the plan.
pub struct PipeSession<T: Read + Write> {
    conn: T,
    accepted: BTreeSet<u32>,
    /// Set after an error: nothing more is sent but `Bye`.
    broken: bool,
}

impl<T: Read + Write> std::fmt::Debug for PipeSession<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PipeSession")
            .field("accepted", &self.accepted)
            .field("broken", &self.broken)
            .finish_non_exhaustive()
    }
}

fn failed(err: &FrameError) -> ToolError {
    ToolError::Failed(format!("{HELPER_GONE} ({err})"))
}

impl<T: Read + Write> PipeSession<T> {
    /// Sends `Hello` with `nonce` and the plan with `steps`, and waits for
    /// the helper to accept them.
    pub fn start(mut conn: T, nonce: &[u8], plan: &Plan, steps: &[u32]) -> Result<Self, ToolError> {
        let hello = Frame::Hello {
            version: PROTOCOL_VERSION,
            nonce: to_hex(nonce),
        };
        write_frame(&mut conn, &hello).map_err(|e| failed(&e))?;
        let request = Frame::Plan {
            plan: Box::new(plan.clone()),
            steps: steps.to_vec(),
        };
        write_frame(&mut conn, &request).map_err(|err| match err {
            FrameError::BadSize(_) => {
                ToolError::Failed("The plan is too large to hand to the elevated helper.".into())
            }
            other => failed(&other),
        })?;
        match read_frame(&mut conn) {
            Ok(Frame::Ready { steps: accepted }) => {
                let accepted: BTreeSet<u32> = accepted.into_iter().collect();
                let asked: BTreeSet<u32> = steps.iter().copied().collect();
                if accepted != asked {
                    return Err(ToolError::Failed(
                        "The elevated helper accepted other steps than the ones asked for.".into(),
                    ));
                }
                Ok(Self {
                    conn,
                    accepted,
                    broken: false,
                })
            }
            Ok(Frame::Error { message }) => Err(ToolError::Failed(format!(
                "The elevated helper refused the plan: {message}"
            ))),
            Ok(_) => Err(ToolError::Failed(
                "The elevated helper answered out of turn.".into(),
            )),
            Err(err) => Err(failed(&err)),
        }
    }

    /// Sends one request for `step` and reads its result.
    fn request(&mut self, step: &Step, frame: Frame) -> Result<serde_json::Value, ToolError> {
        if self.broken {
            return Err(ToolError::Failed(HELPER_GONE.into()));
        }
        if !self.accepted.contains(&step.index) {
            return Err(ToolError::Failed(format!(
                "Step {} was not handed to the elevated helper.",
                step.index.saturating_add(1)
            )));
        }
        let answer = write_frame(&mut self.conn, &frame).and_then(|()| read_frame(&mut self.conn));
        match answer {
            Ok(Frame::StepResult {
                index,
                ok,
                journal,
                error,
            }) if index == step.index => {
                if ok {
                    Ok(journal)
                } else {
                    Err(ToolError::Failed(error.unwrap_or_else(|| {
                        "The step failed in the elevated helper.".into()
                    })))
                }
            }
            Ok(Frame::Error { message }) => {
                self.broken = true;
                Err(ToolError::Failed(format!(
                    "The elevated helper stopped: {message}"
                )))
            }
            Ok(_) => {
                self.broken = true;
                Err(ToolError::Failed(
                    "The elevated helper answered out of turn.".into(),
                ))
            }
            Err(err) => {
                self.broken = true;
                Err(failed(&err))
            }
        }
    }
}

impl<T: Read + Write> ElevatedSession for PipeSession<T> {
    fn run_step(&mut self, step: &Step) -> Result<serde_json::Value, ToolError> {
        self.request(step, Frame::Run { index: step.index })
    }

    fn undo_step(&mut self, step: &Step, journal: &serde_json::Value) -> Result<(), ToolError> {
        self.request(
            step,
            Frame::Undo {
                index: step.index,
                journal: journal.clone(),
            },
        )
        .map(|_| ())
    }
}

impl<T: Read + Write> Drop for PipeSession<T> {
    fn drop(&mut self) {
        // Best effort: the helper also exits when the pipe closes.
        let _ = write_frame(&mut self.conn, &Frame::Bye);
    }
}
