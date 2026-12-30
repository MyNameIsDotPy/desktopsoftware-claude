// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The helper's own copy of the path policy.
//!
//! The helper does not take the policy from the app (a policy object sent
//! over the pipe would be one more thing to trust). It reads the saved
//! settings file itself, read-only, and builds the policy the way the app
//! does: [`PathPolicy::from_settings`] with the roots stored under
//! `agents.roots` and the app's own folders as extra denied paths.
//!
//! The stored form is the app's `AgentSettings` (camelCase):
//! `{"agents":{"roots":[{"path":"C:\\Work","access":"read"|"readWrite"}]}}`.
//! It is read as leniently as the app reads it: a root that doesn't parse
//! is left out.
//!
//! Fails closed: a missing or unreadable file, a missing `agents` object,
//! `roots: null` (the app has not stored its defaults yet) or roots that
//! are not a list all give a policy with **no** roots, never the default
//! roots. Every path a step names is then refused.

use std::path::{Path, PathBuf};

use crate::policy::{PathPolicy, PolicySettings, Root};

/// The settings object that holds the agents' settings.
pub const AGENTS_KEY: &str = "agents";

/// The field of [`AGENTS_KEY`] that holds the roots.
pub const ROOTS_KEY: &str = "roots";

/// The stored roots in the settings text `text`; empty when the text, the
/// object or the list is missing or unreadable. Roots that don't parse are
/// left out.
pub fn roots_from_settings(text: &str) -> PolicySettings {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return PolicySettings::default();
    };
    let Some(serde_json::Value::Array(items)) =
        value.get(AGENTS_KEY).and_then(|a| a.get(ROOTS_KEY))
    else {
        return PolicySettings::default();
    };
    let roots: Vec<Root> = items
        .iter()
        .filter_map(|item| serde_json::from_value(item.clone()).ok())
        .collect();
    PolicySettings { roots }
}

/// The policy from the settings file at `settings_path`, read-only, with
/// `extra_denied` (the app's data and log folders). Roots that are no
/// longer valid are skipped, as in the app. Fails only if the denied list
/// itself can't be built.
pub fn load_policy(settings_path: &Path, extra_denied: Vec<PathBuf>) -> Result<PathPolicy, String> {
    let settings = match std::fs::read_to_string(settings_path) {
        Ok(text) => roots_from_settings(&text),
        Err(err) => {
            if err.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(%err, "elevated helper could not read the settings");
            }
            PolicySettings::default()
        }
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
            "agents": {
                "roots": [
                    { "path": "C:\\Work", "access": "read" },
                    { "path": 1 },
                    { "path": "D:\\Data", "access": "readWrite" }
                ],
                "mcpPort": 1
            }
        }"#;
        let settings = roots_from_settings(text);
        assert_eq!(settings.roots.len(), 2);
        assert_eq!(settings.roots[0].path, PathBuf::from(r"C:\Work"));
        assert_eq!(settings.roots[0].access, Access::Read);
        assert_eq!(settings.roots[1].access, Access::ReadWrite);
    }

    #[test]
    fn missing_or_bad_roots_mean_no_roots() {
        for text in [
            "{}",
            r#"{"agents":{}}"#,
            r#"{"agents":{"roots":null}}"#,
            r#"{"agents":{"roots":"C:\\"}}"#,
            r#"{"agents":null}"#,
            "not json",
            "",
        ] {
            assert!(roots_from_settings(text).roots.is_empty(), "{text}");
        }
    }

    #[test]
    fn a_missing_or_broken_file_gives_an_empty_policy() {
        let dir =
            std::env::temp_dir().join(format!("core-agents-elevated-{}", uuid::Uuid::new_v4()));
        let policy = load_policy(&dir.join("settings.json"), vec![]).unwrap();
        assert!(policy.roots().is_empty());
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, "{ broken").unwrap();
        assert!(load_policy(&path, vec![]).unwrap().roots().is_empty());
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
