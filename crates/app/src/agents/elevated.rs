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

use std::sync::Arc;

use core_agents::elevated::SWITCH;
use core_agents::{AgentStore, ToolRegistry};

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

/// The helper's tools: the app's own registry ([`super::registry`]), so
/// the helper knows exactly the tools and step kinds the app knows. The
/// engine tools get an in-memory store: the helper never opens the agents
/// database (it only runs step handlers). `data` is the app's data folder
/// as [`crate::settings::saved_data_dir`] finds it, the same folder the app
/// passes, so the system change steps use the app's own quarantine and
/// backups.
#[cfg_attr(not(windows), allow(dead_code))]
fn registry(data: &std::path::Path) -> Result<ToolRegistry, String> {
    let store = AgentStore::open_in_memory().map_err(|error| error.to_string())?;
    super::registry(Arc::new(store), data, None)
}

#[cfg(windows)]
fn helper(args: &[String]) -> i32 {
    use core_agents::elevated::{HelperExit, HelperSetup, run_helper};
    let (Some(data), Some(settings_path)) = (
        crate::settings::saved_data_dir(),
        crate::settings::saved_settings_path(),
    ) else {
        return HelperExit::BadArguments.code();
    };
    let registry = match registry(&data) {
        Ok(registry) => registry,
        Err(error) => {
            // Without tools every step would be refused anyway.
            eprintln!("{error}");
            return HelperExit::Refused.code();
        }
    };
    let setup = HelperSetup {
        registry: Arc::new(registry),
        settings_path,
        // The same folders the app's policy always denies.
        extra_denied: super::extra_denied(&data),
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
        let data = crate::settings::saved_data_dir()
            .ok_or("The app's data folder is unknown (no APPDATA).")?;
        let runner = PipeElevatedRunner::new(Arc::new(registry(&data)?));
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

#[cfg(test)]
mod tests {
    use core_agents::Access;
    use core_agents::elevated::settings::roots_from_settings;

    use crate::settings::{AgentRoot, AppSettings};

    /// The helper reads exactly the roots the app saves.
    #[test]
    fn the_helper_reads_the_roots_the_app_saves() {
        let mut settings = AppSettings::default();
        settings.agents.roots = Some(vec![
            AgentRoot {
                path: r"C:\Users\me\Downloads".into(),
                access: Access::ReadWrite,
            },
            AgentRoot {
                path: r"D:\Projects".into(),
                access: Access::Read,
            },
        ]);
        let text = serde_json::to_string(&settings).unwrap();
        let read = roots_from_settings(&text);
        let saved = settings.agents.roots.unwrap();
        assert_eq!(read.roots.len(), saved.len());
        for (read, saved) in read.roots.iter().zip(&saved) {
            assert_eq!(read.path, std::path::PathBuf::from(&saved.path));
            assert_eq!(read.access, saved.access);
        }
    }

    /// Before the app stores its defaults (`roots: null`), the helper has
    /// no roots: it never falls back to the defaults itself.
    #[test]
    fn unsaved_roots_mean_none_in_the_helper() {
        let text = serde_json::to_string(&AppSettings::default()).unwrap();
        assert!(roots_from_settings(&text).roots.is_empty());
    }

    #[test]
    fn the_helper_has_the_app_tools() {
        let data = std::env::temp_dir().join("the-helper-has-the-app-tools");
        let registry = super::registry(&data).unwrap();
        let store = std::sync::Arc::new(core_agents::AgentStore::open_in_memory().unwrap());
        let app = crate::agents::registry(store, &data, None).unwrap();
        let names = |r: &core_agents::ToolRegistry| {
            r.specs().into_iter().map(|s| s.name).collect::<Vec<_>>()
        };
        assert_eq!(names(&registry), names(&app));
        assert_eq!(
            registry.step_handlers().kinds(),
            app.step_handlers().kinds()
        );
        assert!(registry.find("files_move").is_some());
        // The system change tools are there in both, with every kind the
        // helper's allowlist names.
        assert!(registry.find("system_service_set").is_some());
        for kind in core_agents::elevated::allowlist::ELEVATED_KINDS {
            assert!(registry.step_handler(kind).is_some(), "{kind}");
        }
    }
}
