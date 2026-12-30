// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Fingerprints of what a plan touches (ADR-004).
//!
//! A tool takes a [`Fingerprint`] of each path while planning; the executor
//! checks [`Fingerprint::matches_now`] before each step and stops the plan
//! with "changed since you approved it" on a mismatch. Links are not
//! followed: the fingerprint describes the path itself.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use crate::error::ToolError;

/// The state of one path at planning time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Fingerprint {
    /// The path (already checked by the policy).
    pub path: PathBuf,
    /// Whether it existed.
    pub exists: bool,
    /// Whether it was a folder.
    pub is_dir: bool,
    /// Size in bytes (0 when missing).
    pub size: u64,
    /// Last write time in milliseconds since the Unix epoch (0 when missing
    /// or unknown).
    pub modified_ms: i64,
}

impl Fingerprint {
    /// Takes the fingerprint of `path` now. A missing path gives a
    /// fingerprint with `exists: false`; other errors are returned.
    pub fn take(path: &Path) -> Result<Self, ToolError> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => {
                let modified_ms = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
                    .unwrap_or(0);
                Ok(Self {
                    path: path.to_path_buf(),
                    exists: true,
                    is_dir: meta.is_dir(),
                    size: meta.len(),
                    modified_ms,
                })
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self {
                path: path.to_path_buf(),
                exists: false,
                is_dir: false,
                size: 0,
                modified_ms: 0,
            }),
            Err(err) => Err(ToolError::io(path, &err)),
        }
    }

    /// Whether the path is still as it was. Fails closed: if the path
    /// cannot be read now, it does not match.
    pub fn matches_now(&self) -> bool {
        Self::take(&self.path).is_ok_and(|now| now == *self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "core-agents-{name}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn matches_until_the_file_changes() {
        let dir = temp_dir("fingerprint");
        let file = dir.join("a.txt");
        std::fs::write(&file, b"hello").unwrap();

        let fp = Fingerprint::take(&file).unwrap();
        assert!(fp.exists && !fp.is_dir);
        assert_eq!(fp.size, 5);
        assert!(fp.matches_now());

        std::fs::write(&file, b"hello, world").unwrap();
        assert!(!fp.matches_now());

        std::fs::remove_file(&file).unwrap();
        assert!(!fp.matches_now());
        let gone = Fingerprint::take(&file).unwrap();
        assert!(!gone.exists);
        assert!(gone.matches_now());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn folder_fingerprint() {
        let dir = temp_dir("fingerprint-dir");
        let fp = Fingerprint::take(&dir).unwrap();
        assert!(fp.exists && fp.is_dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!fp.matches_now());
    }
}
