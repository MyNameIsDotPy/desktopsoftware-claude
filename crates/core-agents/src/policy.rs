// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The path policy: which folders agents may read and change.
//!
//! **Skeleton only.** Task T1.2 implements the real checks (normalisation on
//! top of `core_cleaner::paths`, Known Folder roots, the always-denied list,
//! reparse points, UNC and device paths; see ADR-008). Until then
//! [`PathPolicy::check_read`] and [`PathPolicy::check_write`] **fail closed**:
//! they refuse every path, whatever the roots, so no tool can reach the file
//! system through an unfinished policy.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// What agents may do inside a root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Access {
    /// Read only: list, search, read text.
    Read,
    /// Read, and change through approved plans.
    ReadWrite,
}

/// One allowed folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Root {
    /// The folder, as configured (T1.2 resolves and normalises it).
    pub path: PathBuf,
    /// What agents may do inside it.
    pub access: Access,
}

/// Why the policy refused a path.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PolicyError {
    /// The policy checks are not implemented yet (until task T1.2); every
    /// path is refused.
    #[error("The path policy is not available yet, so no path is allowed.")]
    NotImplemented,
    /// The path is not inside any allowed folder.
    #[error("{} is outside the folders agents may use.", path.display())]
    OutsideRoots {
        /// The refused path.
        path: PathBuf,
    },
    /// The path is inside a folder agents may only read.
    #[error("{} is in a folder agents may only read.", path.display())]
    ReadOnly {
        /// The refused path.
        path: PathBuf,
    },
    /// The path is always denied (secrets, system folders, the app's data).
    #[error("{} is never available to agents: {reason}", path.display())]
    Denied {
        /// The refused path.
        path: PathBuf,
        /// Why, as a sentence.
        reason: String,
    },
    /// The path is malformed or uses a form that is refused (`..`, links,
    /// UNC or device paths).
    #[error("{} is not an allowed path: {reason}", path.display())]
    Invalid {
        /// The refused path.
        path: PathBuf,
        /// Why, as a sentence.
        reason: String,
    },
}

/// The allowed folders and the checks every path argument goes through.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PathPolicy {
    roots: Vec<Root>,
}

impl PathPolicy {
    /// A policy with these roots.
    pub fn new(roots: Vec<Root>) -> Self {
        Self { roots }
    }

    /// The configured roots.
    pub fn roots(&self) -> &[Root] {
        &self.roots
    }

    /// Checks that agents may read `path` and returns the normalised path
    /// to use instead of the argument.
    ///
    /// **To be implemented by T1.2.** Until then it refuses every path with
    /// [`PolicyError::NotImplemented`] (fail closed).
    pub fn check_read(&self, _path: &Path) -> Result<PathBuf, PolicyError> {
        Err(PolicyError::NotImplemented)
    }

    /// Checks that agents may change `path` (it must be inside a
    /// [`Access::ReadWrite`] root) and returns the normalised path.
    ///
    /// **To be implemented by T1.2.** Until then it refuses every path with
    /// [`PolicyError::NotImplemented`] (fail closed).
    pub fn check_write(&self, _path: &Path) -> Result<PathBuf, PolicyError> {
        Err(PolicyError::NotImplemented)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stub_fails_closed_even_inside_a_root() {
        let dir = std::env::temp_dir();
        let policy = PathPolicy::new(vec![Root {
            path: dir.clone(),
            access: Access::ReadWrite,
        }]);
        let inside = dir.join("file.txt");
        assert_eq!(policy.check_read(&dir), Err(PolicyError::NotImplemented));
        assert_eq!(policy.check_read(&inside), Err(PolicyError::NotImplemented));
        assert_eq!(
            policy.check_write(&inside),
            Err(PolicyError::NotImplemented)
        );
        assert_eq!(
            PathPolicy::default().check_read(Path::new("C:\\")),
            Err(PolicyError::NotImplemented)
        );
    }

    #[test]
    fn roots_serialise_camel_case() {
        let root = Root {
            path: PathBuf::from("x"),
            access: Access::ReadWrite,
        };
        let json = serde_json::to_value(&root).unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "path": "x", "access": "readWrite" })
        );
    }
}
