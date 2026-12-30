// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The path policy in force, built from the settings (ADR-008).
//!
//! [`AppPolicy`] holds the current [`PathPolicy`] and hands a snapshot to
//! every MCP tool call ([`PolicySource`]) and to approvals and undos made
//! in the app. Changing the folders builds a whole new policy, checks every
//! folder through it, and swaps it in; calls already running keep the
//! snapshot they started with.
//!
//! Besides the standard denied list, the app's own data folder and log
//! folder are always denied.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use core_agents::mcp::PolicySource;
use core_agents::{PathPolicy, PolicySettings, Root, SkippedRoot, Source};

use crate::settings::AgentRoot;

/// The stored form of `roots`.
pub fn to_settings(roots: &[Root]) -> Vec<AgentRoot> {
    roots
        .iter()
        .map(|root| AgentRoot {
            path: root.path.display().to_string(),
            access: root.access,
        })
        .collect()
}

/// The policy's form of stored roots.
pub fn from_settings(roots: &[AgentRoot]) -> Vec<Root> {
    roots
        .iter()
        .map(|root| Root {
            path: PathBuf::from(&root.path),
            access: root.access,
        })
        .collect()
}

/// How the policy was first built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Loaded {
    /// From the stored folders.
    Saved,
    /// From the defaults (Downloads, Desktop, Documents), because none
    /// were stored yet; the caller stores them.
    Defaults,
}

/// The policy in force and the folders that could not be used.
pub struct AppPolicy {
    current: RwLock<Arc<PathPolicy>>,
    skipped: Mutex<Vec<SkippedRoot>>,
    extra_denied: Vec<PathBuf>,
}

impl std::fmt::Debug for AppPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppPolicy").finish_non_exhaustive()
    }
}

impl AppPolicy {
    /// The policy from the stored folders, or the defaults when nothing is
    /// stored (`saved` is `None`). An empty stored list stays empty: the
    /// user removed every folder.
    pub fn load(
        saved: Option<&[AgentRoot]>,
        extra_denied: Vec<PathBuf>,
    ) -> Result<(Self, Loaded), String> {
        let (policy, skipped, loaded) = match saved {
            Some(roots) => {
                let (policy, skipped) = PathPolicy::from_settings(
                    PolicySettings {
                        roots: from_settings(roots),
                    },
                    extra_denied.clone(),
                )
                .map_err(|error| error.to_string())?;
                (policy, skipped, Loaded::Saved)
            }
            None => {
                let (policy, skipped) = PathPolicy::with_defaults(extra_denied.clone())
                    .map_err(|error| error.to_string())?;
                (policy, skipped, Loaded::Defaults)
            }
        };
        Ok((
            Self {
                current: RwLock::new(Arc::new(policy)),
                skipped: Mutex::new(skipped),
                extra_denied,
            },
            loaded,
        ))
    }

    /// The policy in force now.
    pub fn current(&self) -> Arc<PathPolicy> {
        self.current
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// The folders that could not be used when the policy was last built.
    pub fn skipped(&self) -> Vec<SkippedRoot> {
        self.skipped
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Checks `roots` through a new policy without putting it in force.
    /// Returns it and the roots it refused, with reasons.
    pub fn build(&self, roots: Vec<Root>) -> Result<(PathPolicy, Vec<SkippedRoot>), String> {
        PathPolicy::from_settings(PolicySettings { roots }, self.extra_denied.clone())
            .map_err(|error| error.to_string())
    }

    /// Puts `policy` in force; later calls get it.
    pub fn replace(&self, policy: PathPolicy, skipped: Vec<SkippedRoot>) {
        *self.current.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(policy);
        *self.skipped.lock().unwrap_or_else(|p| p.into_inner()) = skipped;
    }
}

impl PolicySource for AppPolicy {
    fn snapshot(&self, _source: &Source) -> Arc<PathPolicy> {
        self.current()
    }
}

#[cfg(test)]
mod tests {
    use core_agents::Access;

    use super::*;

    #[test]
    fn roots_convert_both_ways() {
        let stored = vec![
            AgentRoot {
                path: r"D:\Work".into(),
                access: Access::Read,
            },
            AgentRoot {
                path: r"D:\Inbox".into(),
                access: Access::ReadWrite,
            },
        ];
        assert_eq!(to_settings(&from_settings(&stored)), stored);
    }

    #[test]
    fn missing_folders_are_skipped_with_a_reason() {
        let missing =
            std::env::temp_dir().join(format!("app-agents-missing-{}", std::process::id()));
        let stored = vec![AgentRoot {
            path: missing.display().to_string(),
            access: Access::Read,
        }];
        let (policy, loaded) = AppPolicy::load(Some(&stored), Vec::new()).unwrap();
        assert_eq!(loaded, Loaded::Saved);
        assert!(policy.current().roots().is_empty());
        let skipped = policy.skipped();
        assert_eq!(skipped.len(), 1);
        assert!(!skipped[0].reason.is_empty());
    }

    #[test]
    fn an_empty_list_stays_empty() {
        let (policy, loaded) = AppPolicy::load(Some(&[]), Vec::new()).unwrap();
        assert_eq!(loaded, Loaded::Saved);
        assert!(policy.current().roots().is_empty());
        assert!(policy.skipped().is_empty());
    }

    #[test]
    fn relative_denied_paths_are_refused() {
        assert!(AppPolicy::load(Some(&[]), vec![PathBuf::from("data")]).is_err());
    }

    #[test]
    fn replacing_changes_later_snapshots_only() {
        let (policy, _) = AppPolicy::load(Some(&[]), Vec::new()).unwrap();
        let before = policy.snapshot(&Source::External {
            client: "mcp".into(),
        });
        let (next, skipped) = policy
            .build(vec![Root {
                path: PathBuf::from(r"Z:\does-not-exist-anywhere"),
                access: Access::Read,
            }])
            .unwrap();
        assert_eq!(skipped.len(), 1);
        policy.replace(next, skipped);
        assert_eq!(policy.skipped().len(), 1);
        assert!(before.roots().is_empty());
    }
}
