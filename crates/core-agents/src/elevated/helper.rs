// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The helper's side of a session, over any connected byte stream
//! ([`serve`]). The process checks before it (elevated, pipe server) are in
//! [`super::pipe::run_helper`]; this part is tested over in-memory streams.
//!
//! The helper trusts nothing the app sends:
//!
//! 1. `Hello` must carry [`PROTOCOL_VERSION`] and the nonce whose SHA-256
//!    the helper got on its command line;
//! 2. the plan's hash must match its content ([`Plan::hash_matches`]), and
//!    every requested step must pass the allowlist
//!    ([`super::allowlist::check_request`]);
//! 3. the path policy is the helper's own, loaded from the saved settings
//!    ([`super::settings::load_policy`]), and each handler re-checks its
//!    paths against it;
//! 4. before each `Run`, the plan's fingerprints for that step are checked
//!    again (as the executor does), and a step runs at most once;
//! 5. only accepted steps are run or undone; anything else ends the session.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use super::allowlist::check_request;
use super::protocol::{Frame, FrameError, PROTOCOL_VERSION, read_frame, write_frame};
use super::verify::nonce_matches;
use crate::engine::Clock;
use crate::error::ToolError;
use crate::exec::fingerprint_schedule;
use crate::plan::Plan;
use crate::policy::PathPolicy;
use crate::registry::ToolRegistry;
use crate::tool::ToolCtx;

/// How the helper process ends; the value is its exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelperExit {
    /// 0: the app said `Bye`.
    Done = 0,
    /// 2: the command line is not `--agent-elevated <pipe> <nonce-hash>`.
    BadArguments = 2,
    /// 3: the helper is not elevated (started without `runas`).
    NotElevated = 3,
    /// 4: the pipe could not be opened.
    NoPipe = 4,
    /// 5: the pipe's server is not the app that started the helper.
    WrongServer = 5,
    /// 6: wrong protocol version or nonce.
    Handshake = 6,
    /// 7: the plan or a step request was refused.
    Refused = 7,
    /// 8: a frame was malformed, too large or out of turn, or the pipe failed.
    Protocol = 8,
    /// 9: nothing arrived for [`super::IDLE_TIMEOUT`].
    Idle = 9,
    /// 10: the app closed the pipe without `Bye`.
    Disconnected = 10,
}

impl HelperExit {
    /// The process exit code.
    pub fn code(self) -> i32 {
        self as i32
    }
}

/// What [`serve`] needs.
pub struct HelperConfig {
    /// The tools and step handlers, built as the app builds them.
    pub registry: Arc<ToolRegistry>,
    /// The helper's own policy, or why it could not be loaded (sent to the
    /// app as the reason the plan is refused).
    pub policy: Result<Arc<PathPolicy>, String>,
    /// The SHA-256 (hex) of the nonce, from the command line.
    pub nonce_hash: String,
    /// The time, for the steps' context.
    pub clock: Clock,
}

impl std::fmt::Debug for HelperConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HelperConfig")
            .field("registry", &self.registry)
            .field("policy_loaded", &self.policy.is_ok())
            .finish_non_exhaustive()
    }
}

/// Tells the app why the session ends (best effort) and returns `exit`.
fn refuse(conn: &mut impl Write, exit: HelperExit, message: impl Into<String>) -> HelperExit {
    let _ = write_frame(
        conn,
        &Frame::Error {
            message: message.into(),
        },
    );
    exit
}

/// The exit for a frame that could not be read.
fn read_failure(conn: &mut impl Write, err: &FrameError) -> HelperExit {
    match err {
        FrameError::Timeout => HelperExit::Idle,
        FrameError::Closed => HelperExit::Disconnected,
        other => refuse(conn, HelperExit::Protocol, other.to_string()),
    }
}

/// Runs one session on `conn` and returns how it ended.
pub fn serve<T: Read + Write>(conn: &mut T, config: &HelperConfig) -> HelperExit {
    // 1. Hello: version and nonce.
    match read_frame(conn) {
        Ok(Frame::Hello { version, nonce }) => {
            if version != PROTOCOL_VERSION {
                return refuse(
                    conn,
                    HelperExit::Handshake,
                    format!(
                        "The elevated helper speaks protocol version {PROTOCOL_VERSION}, not {version}."
                    ),
                );
            }
            if !nonce_matches(&nonce, &config.nonce_hash) {
                return refuse(
                    conn,
                    HelperExit::Handshake,
                    "The elevated helper was not started for this connection.",
                );
            }
        }
        Ok(_) => return refuse(conn, HelperExit::Protocol, "Expected a hello first."),
        Err(err) => return read_failure(conn, &err),
    }

    // 2. The plan and the steps asked for.
    let (plan, accepted) = match read_frame(conn) {
        Ok(Frame::Plan { plan, steps }) => match check_request(&config.registry, &plan, &steps) {
            Ok(accepted) => (plan, accepted),
            Err(why) => return refuse(conn, HelperExit::Refused, why),
        },
        Ok(_) => return refuse(conn, HelperExit::Protocol, "Expected the plan."),
        Err(err) => return read_failure(conn, &err),
    };
    let policy = match &config.policy {
        Ok(policy) => Arc::clone(policy),
        Err(why) => return refuse(conn, HelperExit::Refused, why.clone()),
    };
    let ready = Frame::Ready {
        steps: accepted.iter().copied().collect(),
    };
    if let Err(err) = write_frame(conn, &ready) {
        return read_failure(conn, &err);
    }

    // 3. Steps, one at a time.
    let mut session = Session {
        plan: &plan,
        accepted,
        ran: BTreeSet::new(),
        registry: &config.registry,
        policy,
        clock: &config.clock,
    };
    loop {
        let reply = match read_frame(conn) {
            Ok(Frame::Run { index }) => session.run(index),
            Ok(Frame::Undo { index, journal }) => session.undo(index, &journal),
            Ok(Frame::Bye) => return HelperExit::Done,
            Ok(_) => return refuse(conn, HelperExit::Protocol, "Expected a step or bye."),
            Err(err) => return read_failure(conn, &err),
        };
        let frame = match reply {
            Ok(frame) => frame,
            Err(why) => return refuse(conn, HelperExit::Refused, why),
        };
        if let Err(err) = write_frame(conn, &frame) {
            return read_failure(conn, &err);
        }
    }
}

/// The accepted plan, while steps arrive.
struct Session<'a> {
    plan: &'a Plan,
    accepted: BTreeSet<u32>,
    ran: BTreeSet<u32>,
    registry: &'a ToolRegistry,
    policy: Arc<PathPolicy>,
    clock: &'a Clock,
}

/// A step's outcome as a frame.
fn result(index: u32, outcome: Result<serde_json::Value, ToolError>) -> Frame {
    match outcome {
        Ok(journal) => Frame::StepResult {
            index,
            ok: true,
            journal,
            error: None,
        },
        Err(err) => Frame::StepResult {
            index,
            ok: false,
            journal: serde_json::Value::Null,
            error: Some(err.to_string()),
        },
    }
}

/// Runs `f`, turning a panic into a readable error.
fn guarded(
    f: impl FnOnce() -> Result<serde_json::Value, ToolError>,
) -> Result<serde_json::Value, ToolError> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| {
        Err(ToolError::Failed(
            "The step stopped unexpectedly; check what it touched.".into(),
        ))
    })
}

impl Session<'_> {
    fn ctx(&self) -> ToolCtx {
        ToolCtx::new(
            self.plan.source.clone(),
            Arc::clone(&self.policy),
            (self.clock)(),
        )
    }

    /// The accepted step `index`, or why the request is refused.
    fn step(&self, index: u32) -> Result<&crate::plan::Step, String> {
        if !self.accepted.contains(&index) {
            return Err(format!(
                "Step {} was not accepted for administrator rights.",
                index.saturating_add(1)
            ));
        }
        usize::try_from(index)
            .ok()
            .and_then(|i| self.plan.steps.get(i))
            .ok_or_else(|| format!("The plan has no step {}.", index.saturating_add(1)))
    }

    fn run(&mut self, index: u32) -> Result<Frame, String> {
        let step = self.step(index)?.clone();
        let step = &step;
        if !self.ran.insert(index) {
            return Err(format!("Step {} already ran.", index.saturating_add(1)));
        }
        let schedule = fingerprint_schedule(self.plan);
        if let Some(changed) = schedule
            .get(index as usize)
            .and_then(|checks| checks.iter().find(|fp| !fp.matches_now()))
        {
            return Ok(result(
                index,
                Err(ToolError::Failed(format!(
                    "This changed since you approved it: {}",
                    changed.path.display()
                ))),
            ));
        }
        let handler = self
            .registry
            .step_handler(&step.kind)
            .ok_or_else(|| format!("No handler runs steps of kind \"{}\".", step.kind))?;
        let ctx = self.ctx();
        Ok(result(index, guarded(|| handler.run(&ctx, step))))
    }

    fn undo(&mut self, index: u32, journal: &serde_json::Value) -> Result<Frame, String> {
        let step = self.step(index)?;
        let handler = self
            .registry
            .step_handler(&step.kind)
            .ok_or_else(|| format!("No handler runs steps of kind \"{}\".", step.kind))?;
        let ctx = self.ctx();
        let outcome = guarded(|| {
            handler
                .undo(&ctx, step, journal)
                .map(|()| serde_json::Value::Null)
        });
        Ok(result(index, outcome))
    }
}
