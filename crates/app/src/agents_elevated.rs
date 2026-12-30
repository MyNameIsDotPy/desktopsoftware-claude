// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The elevated helper mode of the exe (ADR-007, task T1.14):
//! `windows-all-in-one-utility.exe --agent-elevated <pipe> <nonce-hash>`.
//!
//! [`serve_if_asked`] runs first thing in [`crate::run`], before logging,
//! settings, the single-instance check or any window: the helper has no UI.
//! It builds the same tools as the app, loads the agents' folders from the
//! saved settings itself (read-only), and hands over to
//! [`core_agents::elevated::run_helper`], which does every check and serves
//! one plan. The process then exits with the code of
//! [`core_agents::elevated::HelperExit`]:
//!
//! | code | meaning |
//! |------|---------|
//! | 0  | done: the app said goodbye |
//! | 2  | bad arguments |
//! | 3  | not elevated (started without `runas`) |
//! | 4  | the pipe could not be opened |
//! | 5  | the pipe's server is not the app that started the helper |
//! | 6  | wrong protocol version or nonce |
//! | 7  | the plan or a step was refused |
//! | 8  | a malformed message, or the pipe failed |
//! | 9  | nothing arrived for 10 minutes |
//! | 10 | the app closed the pipe without saying goodbye |
//!
//! With the `agent-test-helper` feature, `--agent-elevated-selftest <out>`
//! plays the app's side for `scripts/test-agent-elevated.ps1`: it asks for
//! administrator rights once, runs and undoes the test step
//! `test.admin_echo` in the helper and writes what happened to `<out>`.

use std::path::PathBuf;
use std::sync::Arc;

use core_agents::ToolRegistry;
use core_agents::elevated::SWITCH;

/// The switch of the manual end-to-end test (feature `agent-test-helper`).
#[cfg(feature = "agent-test-helper")]
pub const SELFTEST_SWITCH: &str = "--agent-elevated-selftest";

/// Becomes the elevated helper (and exits) when the exe was started as one.
pub fn serve_if_asked() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some(SWITCH) => std::process::exit(helper(&args[2..])),
        #[cfg(feature = "agent-test-helper")]
        Some(SELFTEST_SWITCH) => std::process::exit(selftest(&args[2..])),
        _ => {}
    }
}

/// The tools and step handlers, as the app registers them.
#[cfg_attr(not(windows), allow(dead_code))]
fn registry() -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    let registered = core_agents::tools::files::register(&mut registry)
        .and_then(|()| core_agents::tools::projects::register(&mut registry))
        .and_then(|()| core_agents::tools::system::register(&mut registry));
    #[cfg(feature = "agent-test-helper")]
    let registered =
        registered.and_then(|()| core_agents::elevated::test_kind::register(&mut registry));
    if let Err(error) = registered {
        // A registry without the failing family: its steps are refused.
        eprintln!("agent tools could not be registered: {error}");
    }
    registry
}

/// The app's data folder and settings file, found as before Tauri starts.
#[cfg_attr(not(windows), allow(dead_code))]
fn data_and_settings() -> Option<(PathBuf, PathBuf)> {
    let data = crate::settings::saved_data_dir()?;
    let settings = data.join("settings.json");
    Some((data, settings))
}

#[cfg(windows)]
fn helper(args: &[String]) -> i32 {
    use core_agents::elevated::{HelperExit, HelperSetup, run_helper};
    let Some((data, settings_path)) = data_and_settings() else {
        return HelperExit::BadArguments.code();
    };
    let setup = HelperSetup {
        registry: Arc::new(registry()),
        settings_path,
        extra_denied: vec![data],
    };
    run_helper(args, setup).code()
}

#[cfg(not(windows))]
fn helper(args: &[String]) -> i32 {
    let _ = args;
    core_agents::elevated::HelperExit::NotElevated.code()
}

/// The app's side of the manual end-to-end test: one UAC prompt, the test
/// step run and undone in the helper, the outcome written to `args[0]`.
#[cfg(all(windows, feature = "agent-test-helper"))]
fn selftest(args: &[String]) -> i32 {
    use core_agents::elevated::PipeElevatedRunner;
    use core_agents::elevated::test_kind;
    use core_agents::exec::ElevatedRunner;
    use core_agents::{Plan, Source};

    let Some(out) = args.first() else {
        return 2;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64);
    let text = "hello from the elevated helper test";
    let outcome = (|| -> Result<serde_json::Value, String> {
        let plan = Plan::new(
            test_kind::draft(text),
            Source::External {
                client: "test-agent-elevated".into(),
            },
            test_kind::TOOL,
            serde_json::json!({ "text": text }),
            now,
        )
        .map_err(|e| e.to_string())?;
        let runner = PipeElevatedRunner::new(Arc::new(registry()));
        let mut session = runner.open(&plan).map_err(|e| e.to_string())?;
        let journal = session
            .run_step(&plan.steps[0])
            .map_err(|e| e.to_string())?;
        session
            .undo_step(&plan.steps[0], &journal)
            .map_err(|e| e.to_string())?;
        // A second run of the same step must be refused by the helper.
        let again = session
            .run_step(&plan.steps[0])
            .err()
            .map(|e| e.to_string());
        Ok(serde_json::json!({
            "appPid": std::process::id(),
            "journal": journal,
            "undone": true,
            "secondRunRefused": again,
        }))
    })();
    let (code, report) = match outcome {
        Ok(report) => (0, serde_json::json!({ "ok": true, "report": report })),
        Err(error) => (1, serde_json::json!({ "ok": false, "error": error })),
    };
    match std::fs::write(out, report.to_string()) {
        Ok(()) => code,
        Err(_) => 3,
    }
}

#[cfg(all(not(windows), feature = "agent-test-helper"))]
fn selftest(_args: &[String]) -> i32 {
    2
}
