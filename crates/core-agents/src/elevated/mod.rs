// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The one-time elevated helper (ADR-007, `docs/agents/security.md`).
//!
//! When an approved plan has a step that needs administrator rights, the
//! executor opens an [`ElevatedSession`](crate::exec::ElevatedSession)
//! through [`PipeElevatedRunner`] (Windows):
//!
//! 1. the app checks the plan against the [`allowlist`] (no prompt for a
//!    plan the helper would refuse);
//! 2. it creates a user-only named pipe with a random name and a random
//!    32-byte nonce;
//! 3. it starts its own exe as `--agent-elevated <pipe> <sha256(nonce)>`
//!    through `runas` (one UAC prompt per plan);
//! 4. it waits up to [`CONNECT_TIMEOUT`] for the client, and checks the
//!    client is the process it started, runs the same exe, is elevated and
//!    runs as the same user ([`verify::verify_client`]);
//! 5. it sends `Hello` (with the nonce) and the plan ([`protocol`]); the
//!    helper re-checks everything ([`helper`]) and answers `Ready`;
//! 6. each admin step goes over as `Run` or `Undo` and comes back as a
//!    `StepResult`; dropping the session sends `Bye` and the helper exits.
//!
//! The helper side ([`run_helper`], called by the app's `--agent-elevated`
//! entry point before any window exists) first checks it is elevated and
//! that the pipe's server is its parent running the same exe
//! ([`verify::verify_server`]).
//!
//! Everything but the Windows calls ([`pipe`]) is plain logic over
//! `Read + Write` streams, tested in-process without elevation; no
//! automated test shows a UAC prompt.

pub mod allowlist;
pub mod helper;
#[cfg(windows)]
pub mod pipe;
pub mod protocol;
pub mod session;
pub mod settings;
#[cfg(any(test, feature = "test-helper"))]
pub mod test_kind;
pub mod verify;

#[cfg(test)]
pub(crate) mod tests;

use std::time::Duration;

pub use helper::{HelperConfig, HelperExit, serve};
#[cfg(windows)]
pub use pipe::{HelperSetup, OwnerWindow, PipeElevatedRunner, run_helper};
pub use session::PipeSession;

/// The command-line switch of the helper mode:
/// `<exe> --agent-elevated <pipe> <nonce-hash>`.
pub const SWITCH: &str = "--agent-elevated";

/// The start of every pipe name; 32 random hex digits follow.
pub const PIPE_PREFIX: &str = r"\\.\pipe\utility-agent-";

/// How long the app waits for the helper to connect (the user may take a
/// while to answer the UAC prompt).
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(120);

/// How long the helper waits for the next message before it exits.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// How long the app waits for one step's result (a restore point can take
/// minutes).
pub const STEP_TIMEOUT: Duration = Duration::from_secs(15 * 60);
