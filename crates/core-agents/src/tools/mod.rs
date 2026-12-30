// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The tools agents can call, one module per family (`system`, `files`,
//! `projects`, `shell`...). Each module has its own `register` function that
//! adds its tools and step handlers to a [`ToolRegistry`](crate::ToolRegistry).

pub mod engine;
pub mod files;
pub mod projects;
pub mod system;
