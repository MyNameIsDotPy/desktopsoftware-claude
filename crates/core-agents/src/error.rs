// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The error a tool or step handler returns.
//!
//! Every message is a readable sentence: it is shown to the agent (as an MCP
//! tool error) and to the user, never as a Rust debug string.

use std::path::{Path, PathBuf};

use crate::policy::PolicyError;

/// Why a tool call, a plan step or an undo failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ToolError {
    /// The arguments do not match the tool's schema or make no sense.
    #[error("The arguments are not valid: {0}")]
    InvalidArgs(String),
    /// The path policy refused a path.
    #[error(transparent)]
    Policy(#[from] PolicyError),
    /// The run was stopped before the tool finished.
    #[error("The action was cancelled.")]
    Cancelled,
    /// Something the call refers to does not exist (a tool, a plan, a file).
    #[error("{0} was not found.")]
    NotFound(String),
    /// A file system operation failed.
    #[error("Could not access {}: {message}", path.display())]
    Io {
        /// The path the operation was about.
        path: PathBuf,
        /// The operating system's message.
        message: String,
    },
    /// Anything else, as a readable sentence.
    #[error("{0}")]
    Failed(String),
}

impl ToolError {
    /// An [`ToolError::Io`] for `path` from a standard I/O error.
    pub fn io(path: &Path, err: &std::io::Error) -> Self {
        Self::Io {
            path: path.to_path_buf(),
            message: err.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_sentences() {
        assert_eq!(
            ToolError::Cancelled.to_string(),
            "The action was cancelled."
        );
        assert_eq!(
            ToolError::NotFound("The tool \"x\"".into()).to_string(),
            "The tool \"x\" was not found."
        );
        let policy: ToolError = PolicyError::OutsideRoots {
            path: PathBuf::from(r"C:\x"),
        }
        .into();
        assert_eq!(
            policy.to_string(),
            r"C:\x is outside the folders agents may use."
        );
    }
}
