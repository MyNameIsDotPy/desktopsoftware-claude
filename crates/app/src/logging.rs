// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Structured logging to a rotating file plus stderr in debug builds.

use std::path::PathBuf;

use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};

/// Initialises tracing. The returned guard must live for the whole program
/// so buffered log lines are flushed on exit.
pub fn init() -> WorkerGuard {
    let directory = log_directory();
    let file_appender = tracing_appender::rolling::daily(&directory, "utility.log");
    let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);

    let filter = EnvFilter::try_from_env("UTILITY_LOG")
        .unwrap_or_else(|_| EnvFilter::new("info,windows_all_in_one_utility=debug"));

    let file_layer = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .with_writer(non_blocking);

    let registry = tracing_subscriber::registry().with(filter).with(file_layer);

    if cfg!(debug_assertions) {
        registry
            .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
            .init();
    } else {
        registry.init();
    }

    guard
}

/// Where log files may go, in order of preference: `data\logs` beside a
/// portable exe, the local app data folder, then the temp folder (the last
/// resort, never created here).
fn log_directory_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(root) = crate::portable_root() {
        candidates.push(root.join("data").join("logs"));
    }
    if let Some(project) =
        directories::ProjectDirs::from("com", "rafatahmed210907", "WindowsAllInOneUtility")
    {
        candidates.push(project.data_local_dir().join("logs"));
    }
    candidates
}

fn temp_log_directory() -> PathBuf {
    std::env::temp_dir().join("windows-all-in-one-utility-logs")
}

/// Directory that receives log files; creates it (the app at its start).
pub fn log_directory() -> PathBuf {
    log_directory_candidates()
        .into_iter()
        .find(|dir| std::fs::create_dir_all(dir).is_ok())
        .unwrap_or_else(temp_log_directory)
}

/// The same directory as [`log_directory`] without creating anything: the
/// first candidate that exists, else the first one. For the elevated
/// helper, which must not create folders as administrator (they could end
/// up owned by Administrators and break the app's own logging).
pub fn log_directory_path() -> PathBuf {
    first_existing_or_first(&log_directory_candidates()).unwrap_or_else(temp_log_directory)
}

fn first_existing_or_first(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates
        .iter()
        .find(|dir| dir.is_dir())
        .or_else(|| candidates.first())
        .cloned()
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn the_path_function_creates_nothing() {
        let base = std::env::temp_dir().join(format!("app-logs-{}", std::process::id()));
        let missing = [base.join("a").join("logs"), base.join("b").join("logs")];
        assert_eq!(first_existing_or_first(&missing), Some(missing[0].clone()));
        assert!(!base.exists(), "nothing may be created");
        std::fs::create_dir_all(&missing[1]).unwrap();
        assert_eq!(first_existing_or_first(&missing), Some(missing[1].clone()));
        assert!(!missing[0].exists());
        std::fs::remove_dir_all(&base).unwrap();
        assert_eq!(first_existing_or_first(&[]), None);
    }

    #[test]
    fn log_directory_path_does_not_create_its_folder() {
        let before: Vec<bool> = log_directory_candidates()
            .iter()
            .map(|dir| dir.exists())
            .collect();
        let _ = log_directory_path();
        let after: Vec<bool> = log_directory_candidates()
            .iter()
            .map(|dir| dir.exists())
            .collect();
        assert_eq!(before, after);
    }
}
