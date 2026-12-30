// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Claude Code, configured through its CLI (ADR-006, verified form):
//!
//! ```text
//! claude mcp add --transport http --scope user utility <url> --header "Authorization: Bearer <token>"
//! claude mcp remove --scope user utility
//! claude mcp get utility
//! ```
//!
//! Each argument is one argv element. The output of `mcp get` shows the
//! header, so it is read for the URL only and never logged or returned.

use std::path::Path;

use super::{CONFIG_TIMEOUT, Runner, SERVER_NAME, bearer};

/// `mcp add` for the user scope with the token header.
pub fn add_args(url: &str, token: &str) -> Vec<String> {
    [
        "mcp",
        "add",
        "--transport",
        "http",
        "--scope",
        "user",
        SERVER_NAME,
        url,
        "--header",
    ]
    .iter()
    .map(|s| s.to_string())
    .chain(std::iter::once(format!("Authorization: {}", bearer(token))))
    .collect()
}

/// `mcp remove` for the user scope.
pub fn remove_args() -> Vec<String> {
    ["mcp", "remove", "--scope", "user", SERVER_NAME]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

/// `mcp get utility`.
pub fn get_args() -> Vec<String> {
    ["mcp", "get", SERVER_NAME]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

/// The URL in the output of `claude mcp get utility` (a line `URL: ...`).
pub fn url_in(output: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let line = line.trim();
        let (key, value) = line.split_once(':')?;
        key.trim()
            .eq_ignore_ascii_case("url")
            .then(|| value.trim().to_string())
            .filter(|url| url.starts_with("http"))
    })
}

/// Whether `utility` is configured, and its URL if shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Configured {
    /// Not configured.
    No,
    /// Configured, with the URL when the output names one.
    Yes(Option<String>),
}

/// Reads whether Claude Code has the `utility` server (read-only).
pub fn configured(runner: &dyn Runner, claude: &Path) -> Result<Configured, String> {
    let output = runner.run(claude, &get_args(), CONFIG_TIMEOUT)?;
    if output.code.is_none() {
        return Err("Claude Code did not answer in time.".into());
    }
    Ok(if output.success() {
        Configured::Yes(url_in(&output.stdout))
    } else {
        Configured::No
    })
}

/// Configures `utility` at `url` with `token`, replacing an existing entry.
pub fn connect(runner: &dyn Runner, claude: &Path, url: &str, token: &str) -> Result<(), String> {
    if configured(runner, claude)? != Configured::No {
        remove(runner, claude)?;
    }
    let output = runner.run(claude, &add_args(url, token), CONFIG_TIMEOUT)?;
    if output.success() {
        Ok(())
    } else {
        // `mcp add` echoes no header on failure in the versions seen, but
        // the reason is cut to its first line and the token removed anyway.
        Err(format!(
            "Claude Code refused the connection: {}.",
            output.reason().replace(token, "<token>")
        ))
    }
}

/// Removes `utility` from the user scope. Not configured counts as done.
pub fn remove(runner: &dyn Runner, claude: &Path) -> Result<(), String> {
    let output = runner.run(claude, &remove_args(), CONFIG_TIMEOUT)?;
    if output.success() || configured(runner, claude)? == Configured::No {
        Ok(())
    } else {
        Err(format!(
            "Claude Code could not remove the connection: {}.",
            output.reason()
        ))
    }
}
