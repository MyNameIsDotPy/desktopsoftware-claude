// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The helper's own copy of the path policy.
//!
//! The helper does not take the policy from the app (a policy object sent
//! over the pipe would be one more thing to trust). It reads the saved
//! settings file itself, read-only, and builds the policy the way the app
//! does: [`PathPolicy::from_settings`] with the roots stored under
//! `agents.roots` (task T1.10's `agents` settings object) and the app's
//! data folder as an extra denied path.
//!
//! Fails closed: a missing file or a missing `agents.roots` gives a policy
//! with **no** roots (every path a step names is then refused), never the
//! default roots; a file that cannot be read or parsed is an error.

use std::path::{Path, PathBuf};

use crate::policy::{PathPolicy, PolicySettings, Root};

/// The settings object that holds the agents' settings.
pub const AGENTS_KEY: &str = "agents";

/// The field of [`AGENTS_KEY`] that holds the roots.
pub const ROOTS_KEY: &str = "roots";

/// The stored roots in the settings text `text` (empty when absent).
pub fn roots_from_settings(text: &str) -> Result<PolicySettings, String> {
    let value: serde_json::Value = serde_json::from_str(text)
        .map_err(|err| format!("The app's settings could not be read: {err}."))?;
    let Some(roots) = value.get(AGENTS_KEY).and_then(|a| a.get(ROOTS_KEY)) else {
        return Ok(PolicySettings::default());
    };
    let roots: Vec<Root> = serde_json::from_value(roots.clone())
        .map_err(|err| format!("The agents' folders in the settings are not valid: {err}."))?;
    Ok(PolicySettings { roots })
}

/// The policy from the settings file at `settings_path`, read-only, with
/// `extra_denied` (the app's data folder). Roots that are no longer valid
/// are skipped, as in the app.
pub fn load_policy(settings_path: &Path, extra_denied: Vec<PathBuf>) -> Result<PathPolicy, String> {
    let settings = match std::fs::read_to_string(settings_path) {
        Ok(text) => roots_from_settings(&text)?,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => PolicySettings::default(),
        Err(err) => return Err(format!("The app's settings could not be read: {err}.")),
    };
    let (policy, skipped) = PathPolicy::from_settings(settings, extra_denied)
        .map_err(|err| format!("The agents' folders could not be used: {err}"))?;
    for root in skipped {
        tracing::warn!(root = %root.name, reason = %root.reason, "elevated helper skipped a root");
    }
    Ok(policy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::Access;

    #[test]
    fn roots_are_read_from_the_agents_object() {
        let text = r#"{
            "theme": "dark",
            "agents": { "roots": [ { "path": "C:\\Work", "access": "read" } ], "other": 1 }
        }"#;
        let settings = roots_from_settings(text).unwrap();
        assert_eq!(settings.roots.len(), 1);
        assert_eq!(settings.roots[0].path, PathBuf::from(r"C:\Work"));
        assert_eq!(settings.roots[0].access, Access::Read);
    }

    #[test]
    fn missing_roots_mean_no_roots() {
        assert!(roots_from_settings("{}").unwrap().roots.is_empty());
        assert!(
            roots_from_settings(r#"{"agents":{}}"#)
                .unwrap()
                .roots
                .is_empty()
        );
    }

    #[test]
    fn bad_settings_are_errors() {
        assert!(roots_from_settings("not json").is_err());
        assert!(roots_from_settings(r#"{"agents":{"roots":"C:\\"}}"#).is_err());
        assert!(roots_from_settings(r#"{"agents":{"roots":[{"path":1}]}}"#).is_err());
    }

    #[test]
    fn a_missing_file_gives_an_empty_policy() {
        let dir =
            std::env::temp_dir().join(format!("core-agents-elevated-{}", uuid::Uuid::new_v4()));
        let policy = load_policy(&dir.join("settings.json"), vec![]).unwrap();
        assert!(policy.roots().is_empty());
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, "{ broken").unwrap();
        assert!(load_policy(&path, vec![]).is_err());
        // Roots that cannot be used are skipped, as in the app.
        std::fs::write(
            &path,
            r#"{"agents":{"roots":[{"path":"Z:\\does\\not\\exist\\at\\all","access":"readWrite"}]}}"#,
        )
        .unwrap();
        assert!(load_policy(&path, vec![]).unwrap().roots().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
