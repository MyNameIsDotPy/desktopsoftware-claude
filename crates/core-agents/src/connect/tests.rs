// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Tests on temp folders and with a fake runner: no real `claude` or
//! `opencode` runs, no real config is touched.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Value, json};

use super::claude::{self, Configured};
use super::opencode;
use super::*;

const URL: &str = "http://127.0.0.1:47615/mcp";
const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// How the fake answers an argv.
type Answer = Box<dyn Fn(&[String]) -> Output + Send + Sync>;

/// Records every argv and answers from a script.
struct Fake {
    calls: Mutex<Vec<Vec<String>>>,
    answer: Answer,
}

impl Fake {
    fn new(answer: impl Fn(&[String]) -> Output + Send + Sync + 'static) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            answer: Box::new(answer),
        }
    }
    fn calls(&self) -> Vec<Vec<String>> {
        self.calls.lock().unwrap().clone()
    }
}

impl Runner for Fake {
    fn run(&self, _program: &Path, args: &[String], _timeout: Duration) -> Result<Output, String> {
        self.calls.lock().unwrap().push(args.to_vec());
        Ok((self.answer)(args))
    }
}

fn ok(stdout: &str) -> Output {
    Output {
        code: Some(0),
        stdout: stdout.into(),
        stderr: String::new(),
    }
}

fn fail(stderr: &str) -> Output {
    Output {
        code: Some(1),
        stdout: String::new(),
        stderr: stderr.into(),
    }
}

fn argv(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn scratch(name: &str) -> PathBuf {
    let folder =
        std::env::temp_dir().join(format!("core-agents-connect-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

#[test]
fn claude_argv_is_exactly_the_verified_form() {
    assert_eq!(
        claude::add_args(URL, TOKEN),
        argv(&[
            "mcp",
            "add",
            "--transport",
            "http",
            "--scope",
            "user",
            "utility",
            URL,
            "--header",
            &format!("Authorization: Bearer {TOKEN}"),
        ])
    );
    assert_eq!(
        claude::remove_args(),
        argv(&["mcp", "remove", "--scope", "user", "utility"])
    );
    assert_eq!(claude::get_args(), argv(&["mcp", "get", "utility"]));
}

#[test]
fn claude_connect_adds_when_missing() {
    let fake = Fake::new(|args| {
        if args[1] == "get" {
            fail("No MCP server found")
        } else {
            ok("Added")
        }
    });
    claude::connect(&fake, Path::new("C:\\bin\\claude.exe"), URL, TOKEN).unwrap();
    assert_eq!(
        fake.calls(),
        vec![claude::get_args(), claude::add_args(URL, TOKEN)]
    );
}

#[test]
fn claude_connect_replaces_an_existing_entry() {
    let removed = Mutex::new(false);
    let fake = Fake::new(move |args| match args[1].as_str() {
        "get" if !*removed.lock().unwrap() => {
            ok("utility:\n  Type: http\n  URL: http://127.0.0.1:47616/mcp\n")
        }
        "get" => fail("No MCP server found"),
        "remove" => {
            *removed.lock().unwrap() = true;
            ok("Removed")
        }
        _ => ok("Added"),
    });
    claude::connect(&fake, Path::new("claude"), URL, TOKEN).unwrap();
    assert_eq!(
        fake.calls(),
        vec![
            claude::get_args(),
            claude::remove_args(),
            claude::add_args(URL, TOKEN)
        ]
    );
}

#[test]
fn claude_errors_never_show_the_token() {
    let fake = Fake::new(|args| {
        if args[1] == "get" {
            fail("none")
        } else {
            fail(&format!("bad header Authorization: Bearer {TOKEN}"))
        }
    });
    let error = claude::connect(&fake, Path::new("claude"), URL, TOKEN).unwrap_err();
    assert!(!error.contains(TOKEN), "{error}");
    assert!(error.contains("<token>"));
}

#[test]
fn claude_get_output_gives_the_url() {
    let fake = Fake::new(|_| {
        ok(
            "utility:\n  Scope: User config\n  Type: http\n  URL: http://127.0.0.1:47615/mcp\n  Headers:\n    Authorization: Bearer x\n",
        )
    });
    assert_eq!(
        claude::configured(&fake, Path::new("claude")).unwrap(),
        Configured::Yes(Some(URL.into()))
    );
    let missing = Fake::new(|_| fail("No MCP server found with name: utility"));
    assert_eq!(
        claude::configured(&missing, Path::new("claude")).unwrap(),
        Configured::No
    );
    assert_eq!(claude::url_in("Url: ftp://x"), None);
}

#[test]
fn claude_remove_of_a_missing_entry_is_done() {
    let fake = Fake::new(|_| fail("No MCP server found"));
    claude::remove(&fake, Path::new("claude")).unwrap();
}

#[test]
fn opencode_merge_into_a_fresh_file() {
    let text = opencode::merge(None, URL, TOKEN).unwrap();
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        value,
        json!({"mcp": {"servers": {"utility": {
            "type": "remote", "url": URL,
            "headers": {"Authorization": format!("Bearer {TOKEN}")},
            "oauth": false, "codemode": false
        }}}})
    );
}

#[test]
fn opencode_merge_keeps_everything_else_and_updates_ours() {
    let existing = r#"{
  "plugins": ["a"],
  "providers": {"ollama": {"url": "http://127.0.0.1:11434"}},
  "mcp": {"servers": {"gdrive": {"type": "remote", "url": "https://x"}, "utility": {"type": "remote", "url": "http://127.0.0.1:1/mcp"}}}
}"#;
    let text = opencode::merge(Some(existing), URL, TOKEN).unwrap();
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["plugins"], json!(["a"]));
    assert_eq!(
        value["providers"]["ollama"]["url"],
        "http://127.0.0.1:11434"
    );
    assert_eq!(
        value["mcp"]["servers"]["gdrive"],
        json!({"type": "remote", "url": "https://x"})
    );
    assert_eq!(value["mcp"]["servers"]["utility"]["url"], URL);
    assert_eq!(opencode::configured_url(&text).as_deref(), Some(URL));
}

#[test]
fn opencode_refuses_what_it_cannot_read() {
    for bad in [
        "{ broken",
        "{\"a\": 1 \"b\": 2}",
        "{'a': 1}",
        "[1,2]",
        "{\"mcp\": 5}",
        "{\"mcp\": {\"servers\": []}}",
    ] {
        assert!(opencode::merge(Some(bad), URL, TOKEN).is_err(), "{bad}");
    }
    assert!(opencode::remove("not json").is_err());
}

/// A config as a person writes it: comments, their own key order, trailing
/// commas, odd indentation.
const HAND_WRITTEN: &str = "// my OpenCode setup\n{\n    \"providers\": { \"ollama\": {\"url\": \"http://127.0.0.1:11434\"} },  // local\n  \"plugins\":[\"b\",\"a\",],\n\t\"mcp\": {\n      \"servers\": {\n          \"gdrive\": { \"type\": \"remote\", \"url\": \"https://x\" },\n          /* keep this */ \"zeta\": {\"type\":\"remote\",\"url\":\"https://z\"},\n      },\n   },\n   \"agent\": {}\n}\n";

#[test]
fn opencode_edits_only_our_entry_in_a_hand_written_file() {
    let connected = opencode::merge(Some(HAND_WRITTEN), URL, TOKEN).unwrap();
    assert_eq!(opencode::configured_url(&connected).as_deref(), Some(URL));
    // Everything else is byte for byte the same: the original survives as
    // the file with our entry taken out, and every original line is there.
    for line in HAND_WRITTEN.lines() {
        assert!(
            connected.contains(line.trim_end()),
            "lost line: {line:?}\n---\n{connected}"
        );
    }
    let disconnected = opencode::remove(&connected).unwrap().unwrap();
    assert_eq!(disconnected, HAND_WRITTEN);
    // Replacing our entry (a new port) changes only it as well.
    let moved = opencode::merge(Some(&connected), "http://127.0.0.1:47616/mcp", TOKEN).unwrap();
    assert_eq!(opencode::remove(&moved).unwrap().unwrap(), HAND_WRITTEN);
}

#[test]
fn opencode_file_round_trip_restores_the_exact_bytes() {
    let folder = scratch("bytes");
    let path = folder.join("opencode.json");
    std::fs::write(&path, HAND_WRITTEN).unwrap();
    opencode::connect_file(&path, URL, TOKEN).unwrap();
    assert_eq!(
        std::fs::read_to_string(opencode::backup_path(&path)).unwrap(),
        HAND_WRITTEN
    );
    opencode::disconnect_file(&path).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), HAND_WRITTEN);
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn opencode_creates_mcp_and_servers_when_missing() {
    let original = "{\n  // only providers\n  \"providers\": {},\n}\n";
    let connected = opencode::merge(Some(original), URL, TOKEN).unwrap();
    assert!(
        connected.starts_with("{\n  // only providers\n  \"providers\": {},\n"),
        "{connected}"
    );
    assert_eq!(opencode::configured_url(&connected).as_deref(), Some(URL));
    let tree = jsonc_parser::cst::CstRootNode::parse(&connected, &Default::default()).unwrap();
    let value: Value = tree.to_serde_value().unwrap();
    assert_eq!(value["mcp"]["servers"]["utility"]["codemode"], json!(false));
}

#[test]
fn opencode_remove_takes_only_ours() {
    let text = opencode::merge(
        Some(r#"{"mcp":{"servers":{"gdrive":{"url":"https://x"}}}}"#),
        URL,
        TOKEN,
    )
    .unwrap();
    let removed = opencode::remove(&text).unwrap().unwrap();
    let value: Value = serde_json::from_str(&removed).unwrap();
    assert_eq!(
        value,
        json!({"mcp": {"servers": {"gdrive": {"url": "https://x"}}}})
    );
    assert_eq!(opencode::remove(&removed).unwrap(), None);
}

#[test]
fn opencode_files_back_up_once_and_refuse_damaged_ones() {
    let folder = scratch("files");
    let path = folder.join("opencode.json");
    let original = r#"{"plugins":["mine"]}"#;
    std::fs::write(&path, original).unwrap();
    opencode::connect_file(&path, URL, TOKEN).unwrap();
    let backup = opencode::backup_path(&path);
    assert_eq!(backup.file_name().unwrap(), "opencode.json.before-utility");
    assert_eq!(std::fs::read_to_string(&backup).unwrap(), original);
    // A second connect keeps the first backup.
    opencode::connect_file(&path, "http://127.0.0.1:47616/mcp", TOKEN).unwrap();
    assert_eq!(std::fs::read_to_string(&backup).unwrap(), original);
    assert_eq!(
        opencode::read_configured(&path).unwrap().as_deref(),
        Some("http://127.0.0.1:47616/mcp")
    );
    opencode::disconnect_file(&path).unwrap();
    assert_eq!(opencode::read_configured(&path).unwrap(), None);
    let left: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(left["plugins"], json!(["mine"]));
    // A damaged file is left exactly as it is.
    std::fs::write(&path, "{ broken").unwrap();
    assert!(opencode::connect_file(&path, URL, TOKEN).is_err());
    assert!(opencode::disconnect_file(&path).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ broken");
    // No file yet: made without a backup.
    let fresh = folder.join("new").join("opencode.json");
    opencode::connect_file(&fresh, URL, TOKEN).unwrap();
    assert!(!opencode::backup_path(&fresh).exists());
    opencode::disconnect_file(&folder.join("missing.json")).unwrap();
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn opencode_config_dir_from_debug_paths() {
    let output = "home       C:\\Users\\me\ndata       C:\\Users\\me\\.local\\share\\opencode\nconfig     C:\\Users\\me\\.config\\opencode\nconfigx    C:\\nope\n";
    assert_eq!(
        opencode::config_dir_in(output),
        Some(PathBuf::from("C:\\Users\\me\\.config\\opencode"))
    );
    assert_eq!(opencode::config_dir_in("config relative\\path"), None);
    let fake = Fake::new(|_| ok("config     C:\\Users\\me\\.config\\opencode\n"));
    assert_eq!(
        opencode::config_path(&fake, Some(Path::new("opencode.cmd"))),
        Some(PathBuf::from(
            "C:\\Users\\me\\.config\\opencode\\opencode.json"
        ))
    );
    assert_eq!(fake.calls(), vec![argv(&["debug", "paths"])]);
}

#[test]
fn programs_are_found_with_their_extension() {
    let path = OsString::from("C:\\one;relative;C:\\two");
    let there = |p: &Path| {
        p == Path::new("C:\\two\\opencode.cmd") || p == Path::new("relative\\claude.exe")
    };
    if cfg!(windows) {
        assert_eq!(
            find_program_in("opencode", &path, Some(".COM;.EXE;.BAT;.CMD"), &there),
            Some(PathBuf::from("C:\\two\\opencode.cmd"))
        );
        // Relative PATH entries are skipped.
        assert_eq!(find_program_in("claude", &path, None, &there), None);
    }
}

#[test]
fn versions_are_the_first_line() {
    let fake = Fake::new(|_| ok("\n2.1.330 (Claude Code)\nmore\n"));
    assert_eq!(
        version(&fake, Path::new("claude")).as_deref(),
        Some("2.1.330 (Claude Code)")
    );
    assert_eq!(fake.calls(), vec![argv(&["--version"])]);
    let broken = Fake::new(|_| fail("x"));
    assert_eq!(version(&broken, Path::new("claude")), None);
}

#[test]
fn client_names() {
    assert_eq!(ClientKind::ClaudeCode.name(), "claude-code");
    assert_eq!(ClientKind::OpenCode.name(), "opencode");
    assert_eq!(ClientKind::parse("openCode"), Some(ClientKind::OpenCode));
    assert_eq!(
        ClientKind::parse("claude-code"),
        Some(ClientKind::ClaudeCode)
    );
    assert_eq!(ClientKind::parse("codex"), None);
    assert_eq!(
        serde_json::to_value(ClientKind::ClaudeCode).unwrap(),
        json!("claudeCode")
    );
}
