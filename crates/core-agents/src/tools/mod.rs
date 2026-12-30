// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The tools agents can call, one module per family (`system`, `files`,
//! `projects`, `shell`...). Each module has its own `register` function that
//! adds its tools and step handlers to a [`ToolRegistry`](crate::ToolRegistry).
//! [`args`] and [`output`] are shared helpers.

pub(crate) mod args;
pub mod engine;
pub mod files;
pub mod output;
pub mod projects;
pub mod shell;
pub mod system;

use std::sync::Arc;

use crate::registry::{RegistryError, ToolRegistry};
use crate::store::AgentStore;

/// Every tool agents get (engine, files, system, projects, shell), registered
/// in one place: the app's engine and the elevated helper build the same
/// registry from it, so the helper knows exactly the tools and step kinds
/// the app knows. (The helper's allowlist still refuses every `shell.*` step.)
pub fn default_registry(store: Arc<AgentStore>) -> Result<ToolRegistry, RegistryError> {
    let mut registry = ToolRegistry::new();
    engine::register(&mut registry, store)?;
    files::register(&mut registry)?;
    system::register(&mut registry)?;
    projects::register(&mut registry)?;
    shell::register(&mut registry)?;
    Ok(registry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_registry_offers_run_command() {
        let store = Arc::new(AgentStore::open_in_memory().expect("store"));
        let registry = default_registry(store).expect("registry");
        assert!(registry.find("run_command").is_some());
        assert!(registry.step_handler("shell.run").is_some());
    }
}
