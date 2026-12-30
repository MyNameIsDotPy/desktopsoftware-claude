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
//! Rules: every other key is kept; a file that doesn't parse as a JSON
//! object is never touched; before the first change the file is copied
//! once to `opencode.json.before-utility`; writes are all or nothing (a temp
//! file, then a rename). Disconnecting removes only `mcp.servers.utility`.
//!
//! Limitation: the file is rewritten by `serde_json`, pretty-printed with
//! two spaces and with object keys in alphabetical order; comments are not
//! supported (such a file doesn't parse and is refused).

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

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
pub fn entry(url: &str, token: &str) -> Value {
    json!({
        "type": "remote",
        "url": url,
        "headers": { "Authorization": bearer(token) },
        "oauth": false,
        "codemode": false,
    })
}

fn parse(text: &str) -> Result<Map<String, Value>, String> {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err("The OpenCode config is not a JSON object, so it was left as it is.".into()),
        Err(error) => Err(format!(
            "The OpenCode config could not be read ({error}), so it was left as it is. Fix it or remove the comments, then try again."
        )),
    }
}

/// The config text with `mcp.servers.utility` set; `text` is `None` for a
/// new file. Refuses text that isn't a JSON object, and an `mcp` or
/// `mcp.servers` that isn't an object.
pub fn merge(text: Option<&str>, url: &str, token: &str) -> Result<String, String> {
    let mut root = match text {
        Some(text) if !text.trim().is_empty() => parse(text)?,
        _ => Map::new(),
    };
    let mcp = root
        .entry("mcp")
        .or_insert_with(|| Value::Object(Map::new()));
    let Value::Object(mcp) = mcp else {
        return Err("The OpenCode config has an \"mcp\" value that is not an object, so it was left as it is.".into());
    };
    let servers = mcp
        .entry("servers")
        .or_insert_with(|| Value::Object(Map::new()));
    let Value::Object(servers) = servers else {
        return Err("The OpenCode config has an \"mcp.servers\" value that is not an object, so it was left as it is.".into());
    };
    servers.insert(SERVER_NAME.into(), entry(url, token));
    to_text(&Value::Object(root))
}

/// The config text without `mcp.servers.utility`, or `None` when it has no
/// such entry (nothing to write).
pub fn remove(text: &str) -> Result<Option<String>, String> {
    let mut root = parse(text)?;
    let removed = root
        .get_mut("mcp")
        .and_then(Value::as_object_mut)
        .and_then(|mcp| mcp.get_mut("servers"))
        .and_then(Value::as_object_mut)
        .and_then(|servers| servers.remove(SERVER_NAME))
        .is_some();
    if !removed {
        return Ok(None);
    }
    to_text(&Value::Object(root)).map(Some)
}

/// The URL of `mcp.servers.utility`, if the text has that entry.
pub fn configured_url(text: &str) -> Option<String> {
    let root = parse(text).ok()?;
    let utility = root.get("mcp")?.get("servers")?.get(SERVER_NAME)?;
    Some(
        utility
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    )
}

fn to_text(value: &Value) -> Result<String, String> {
    serde_json::to_string_pretty(value)
        .map(|mut text| {
            text.push('\n');
            text
        })
        .map_err(|error| format!("The OpenCode config could not be written: {error}."))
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
