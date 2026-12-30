// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! OpenCode, configured by editing its JSON config (ADR-006, verified
//! form). The entry is
//!
//! ```json
//! "mcp": { "servers": { "utility": {
//!   "type": "remote", "url": "<url>",
//!   "headers": { "Authorization": "Bearer <token>" },
//!   "oauth": false, "codemode": false } } }
//! ```
//!
//! The file is edited in place with a concrete syntax tree
//! (`jsonc-parser`): only `mcp.servers.utility` is inserted, replaced or
//! removed (with `mcp` and `servers` created when missing); every other
//! byte, including comments, key order, trailing commas and indentation,
//! stays as it was. JSONC (comments, trailing commas) is accepted, as
//! OpenCode accepts it; anything else that doesn't parse, or isn't an
//! object, is never touched. Before the first change the file is copied
//! once to `opencode.json.before-utility`; writes are all or nothing (a temp
//! file, then a rename).

use std::io::Write;
use std::path::{Path, PathBuf};

use jsonc_parser::ParseOptions;
use jsonc_parser::cst::{CstInputValue, CstObject, CstRootNode};
use serde_json::Value;

use super::{Runner, SERVER_NAME, VERSION_TIMEOUT, bearer};

/// The config file name.
pub const CONFIG_FILE: &str = "opencode.json";

/// The suffix of the one-time backup.
pub const BACKUP_SUFFIX: &str = ".before-utility";

/// The `config` folder in the output of `opencode debug paths` (lines of
/// `name   path`).
pub fn config_dir_in(output: &str) -> Option<PathBuf> {
    output.lines().find_map(|line| {
        let line = line.trim();
        let rest = line.strip_prefix("config")?;
        if !rest.starts_with(char::is_whitespace) {
            return None;
        }
        let path = PathBuf::from(rest.trim());
        path.is_absolute().then_some(path)
    })
}

/// The config file: from `opencode debug paths`, else
/// `%USERPROFILE%\.config\opencode\opencode.json`.
pub fn config_path(runner: &dyn Runner, opencode: Option<&Path>) -> Option<PathBuf> {
    let asked = opencode.and_then(|program| {
        let args = ["debug".to_string(), "paths".to_string()];
        let output = runner.run(program, &args, VERSION_TIMEOUT).ok()?;
        output
            .success()
            .then(|| config_dir_in(&output.stdout))
            .flatten()
    });
    let dir = asked.or_else(|| {
        let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
        Some(PathBuf::from(home).join(".config").join("opencode"))
    })?;
    Some(dir.join(CONFIG_FILE))
}

/// The entry for `url` and `token`.
pub fn entry(url: &str, token: &str) -> CstInputValue {
    let text = |value: &str| CstInputValue::String(value.to_string());
    CstInputValue::Object(vec![
        ("type".into(), text("remote")),
        ("url".into(), text(url)),
        (
            "headers".into(),
            CstInputValue::Object(vec![("Authorization".into(), text(&bearer(token)))]),
        ),
        ("oauth".into(), CstInputValue::Bool(false)),
        ("codemode".into(), CstInputValue::Bool(false)),
    ])
}

/// JSONC as OpenCode reads it: comments and trailing commas, nothing looser.
fn options() -> ParseOptions {
    ParseOptions {
        allow_comments: true,
        allow_trailing_commas: true,
        allow_loose_object_property_names: false,
        allow_missing_commas: false,
        allow_single_quoted_strings: false,
        allow_hexadecimal_numbers: false,
        allow_unary_plus_numbers: false,
        allow_bare_decimal_point_numbers: false,
        allow_non_finite_numbers: false,
        allow_extended_string_escapes: false,
    }
}

/// The tree of `text` and its root object.
fn parse(text: &str) -> Result<(CstRootNode, CstObject), String> {
    let root = CstRootNode::parse(text, &options()).map_err(|error| {
        format!("The OpenCode config could not be read ({error}), so it was left as it is. Fix it, then try again.")
    })?;
    let object = match root.value() {
        None => root.object_value_or_set(),
        Some(_) => root
            .object_value()
            .ok_or("The OpenCode config is not a JSON object, so it was left as it is.")?,
    };
    Ok((root, object))
}

/// The config text with `mcp.servers.utility` set; `text` is `None` for a
/// new file. Refuses text that doesn't parse, isn't an object, or has an
/// `mcp` or `mcp.servers` that isn't an object.
pub fn merge(text: Option<&str>, url: &str, token: &str) -> Result<String, String> {
    let (root, object) = parse(text.unwrap_or(""))?;
    let mcp = object.object_value_or_create("mcp").ok_or(
        "The OpenCode config has an \"mcp\" value that is not an object, so it was left as it is.",
    )?;
    let servers = mcp
        .object_value_or_create("servers")
        .ok_or("The OpenCode config has an \"mcp.servers\" value that is not an object, so it was left as it is.")?;
    match servers.get(SERVER_NAME) {
        Some(existing) => existing.set_value(entry(url, token)),
        None => {
            servers.append(SERVER_NAME, entry(url, token));
        }
    }
    let mut out = root.to_string();
    if text.is_none_or(|t| t.trim().is_empty()) && !out.ends_with('\n') {
        out.push('\n');
    }
    Ok(out)
}

/// The config text without `mcp.servers.utility`, or `None` when it has no
/// such entry (nothing to write).
pub fn remove(text: &str) -> Result<Option<String>, String> {
    let (root, object) = parse(text)?;
    let Some(ours) = object
        .object_value("mcp")
        .and_then(|mcp| mcp.object_value("servers"))
        .and_then(|servers| servers.get(SERVER_NAME))
    else {
        return Ok(None);
    };
    ours.remove();
    Ok(Some(root.to_string()))
}

/// The URL of `mcp.servers.utility`, if the text has that entry.
pub fn configured_url(text: &str) -> Option<String> {
    let (root, _) = parse(text).ok()?;
    let value = root.to_serde_value()?;
    let utility = value.get("mcp")?.get("servers")?.get(SERVER_NAME)?;
    Some(
        utility
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    )
}

/// The one-time backup path next to `path`.
pub fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(BACKUP_SUFFIX);
    path.with_file_name(name)
}

/// Writes `text` to `path` all or nothing.
fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    let failed =
        |error: std::io::Error| format!("The OpenCode config could not be saved: {error}.");
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder).map_err(failed)?;
    }
    let mut temp_name = path.file_name().unwrap_or_default().to_os_string();
    temp_name.push(".utility-tmp");
    let temp = path.with_file_name(temp_name);
    let mut file = std::fs::File::create(&temp).map_err(failed)?;
    file.write_all(text.as_bytes()).map_err(failed)?;
    file.sync_all().map_err(failed)?;
    drop(file);
    std::fs::rename(&temp, path).map_err(|error| {
        let _ = std::fs::remove_file(&temp);
        failed(error)
    })
}

/// Reads the config; `None` when there is no file.
fn read(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("The OpenCode config could not be read: {error}.")),
    }
}

/// The URL configured in the file at `path`, if any.
pub fn read_configured(path: &Path) -> Result<Option<String>, String> {
    Ok(read(path)?.as_deref().and_then(configured_url))
}

/// Sets `mcp.servers.utility` in the file at `path`, after a one-time
/// backup of an existing file.
pub fn connect_file(path: &Path, url: &str, token: &str) -> Result<(), String> {
    let current = read(path)?;
    let next = merge(current.as_deref(), url, token)?;
    if current.is_some() {
        let backup = backup_path(path);
        if !backup.exists() {
            std::fs::copy(path, &backup).map_err(|error| {
                format!(
                    "The OpenCode config could not be backed up, so it was left as it is: {error}."
                )
            })?;
        }
    }
    write_atomic(path, &next)
}

/// Removes `mcp.servers.utility` from the file at `path`; a missing file or
/// entry counts as done.
pub fn disconnect_file(path: &Path) -> Result<(), String> {
    let Some(current) = read(path)? else {
        return Ok(());
    };
    match remove(&current)? {
        Some(next) => write_atomic(path, &next),
        None => Ok(()),
    }
}
