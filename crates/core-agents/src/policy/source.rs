// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Where the policy in force comes from.
//!
//! The user can change the agents' folders at any time, so nothing keeps a
//! policy for long: each tool call (MCP server), each approval and each undo
//! ([`Engine`](crate::engine::Engine)) asks its [`PolicySource`] for the
//! policy as it is at that moment. The app implements it over its settings;
//! [`FixedPolicy`] serves tests and simple embeddings.

use std::sync::Arc;

use super::PathPolicy;
use crate::tool::Source;

/// Gives each tool call, approval or undo the path policy in force for its
/// caller.
pub trait PolicySource: Send + Sync {
    /// The policy for work on behalf of `source`, as it is now.
    fn snapshot(&self, source: &Source) -> Arc<PathPolicy>;
}

/// The same policy for every caller.
#[derive(Debug, Clone)]
pub struct FixedPolicy(pub Arc<PathPolicy>);

impl PolicySource for FixedPolicy {
    fn snapshot(&self, _source: &Source) -> Arc<PathPolicy> {
        self.0.clone()
    }
}
