// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The tools agents can call, one module per area (see
//! `docs/agents/tools.md`). Each module has a `register` function that adds
//! its tools and step handlers to a [`ToolRegistry`](crate::ToolRegistry).

pub mod files;
