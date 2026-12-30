// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! A stand-in for a runner CLI (T2.6), so the runner tests never start a
//! real Claude Code or OpenCode. Standard library only.
//!
//! It reads all of stdin, then:
//!
//! - with `STANDIN_DUMP=<file>`, writes what it got to that file, one item
//!   per line: `cwd\t<folder>`, `arg\t<argument>`, `env\t<NAME>=<value>`,
//!   `stdin\t<text>` (line breaks in values written as `\n`);
//! - with `STANDIN_FIXTURE=<file>`, prints the file's lines to stdout one by
//!   one, flushing each, except directive lines:
//!   - `#!sleep <ms>`: waits;
//!   - `#!hang`: waits for an hour;
//!   - `#!tick <ms>`: prints `{"type":"tick"}` every `<ms>` forever;
//!   - `#!stderr <text>`: writes the text to stderr;
//!   - `#!stderr-bulk <bytes>`: writes that many `x` to stderr;
//!   - `#!spawn-child`: starts a copy of itself as a child that writes its
//!     process id to `STANDIN_PID_FILE` and waits for two minutes;
//!   - `#!exit <code>`: exits at once with that code;
//!   - `#!mcp-call <tool> <opencode|claude>`: calls `<tool>` (no
//!     arguments) on the MCP server named in the runner's config, the way
//!     the real CLI would (`initialize`, `notifications/initialized`,
//!     `tools/call` over Streamable HTTP with the bearer token), and prints
//!     the result as that CLI's stream line. The config is read from env
//!     `OPENCODE_CONFIG_CONTENT` (opencode) or the argument after
//!     `--mcp-config` (claude): its `"url"` and `"Authorization"` values.
//!     A failure prints the CLI's error line and exits with code 1;
//! - exits with `STANDIN_EXIT` (default 0).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

/// `text` as the inside of a JSON string.
fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// The JSON string value after `"key":"` in `text` (compact JSON).
fn json_value(text: &str, key: &str) -> Option<String> {
    let start = text.find(&format!("\"{key}\":\""))? + key.len() + 4;
    let end = text[start..].find('"')? + start;
    Some(text[start..end].to_owned())
}

/// The runner config holding the MCP server: from the environment
/// (OpenCode) or the argument after `--mcp-config` (Claude Code).
fn mcp_config(kind: &str) -> Option<String> {
    match kind {
        "opencode" => std::env::var("OPENCODE_CONFIG_CONTENT").ok(),
        _ => {
            let args: Vec<String> = std::env::args().collect();
            let at = args.iter().position(|a| a == "--mcp-config")?;
            args.get(at + 1).cloned()
        }
    }
}

/// Decodes an HTTP/1.1 chunked body.
fn dechunk(mut body: &str) -> String {
    let mut out = String::new();
    while let Some(line_end) = body.find("\r\n") {
        let size = usize::from_str_radix(body[..line_end].trim(), 16).unwrap_or(0);
        if size == 0 {
            break;
        }
        let start = line_end + 2;
        let end = (start + size).min(body.len());
        out.push_str(&body[start..end]);
        body = body.get(end + 2..).unwrap_or("");
    }
    out
}

/// One POST to the MCP endpoint: (the `Mcp-Session-Id`, the body).
fn post(
    url: &str,
    token: &str,
    session: Option<&str>,
    body: &str,
) -> Result<(Option<String>, String), String> {
    let rest = url.strip_prefix("http://").ok_or("not an http url")?;
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let mut stream = TcpStream::connect(host).map_err(|e| e.to_string())?;
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .map_err(|e| e.to_string())?;
    let mut request = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}\r\nAuthorization: {token}\r\n\
         Content-Type: application/json\r\nAccept: application/json, text/event-stream\r\n\
         MCP-Protocol-Version: 2025-06-18\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    if let Some(session) = session {
        request.push_str(&format!("Mcp-Session-Id: {session}\r\n"));
    }
    request.push_str("\r\n");
    request.push_str(body);
    stream
        .write_all(request.as_bytes())
        .map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    let _ = stream.read_to_end(&mut raw);
    let raw = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = raw.split_once("\r\n\r\n").ok_or("no HTTP answer")?;
    let status = head.lines().next().unwrap_or_default();
    if !status.contains(" 200") && !status.contains(" 202") {
        return Err(format!("the server answered {status}"));
    }
    let header = |name: &str| {
        head.lines().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case(name)
                .then(|| v.trim().to_owned())
        })
    };
    let body = if header("transfer-encoding").is_some_and(|v| v.contains("chunked")) {
        dechunk(body)
    } else {
        body.to_owned()
    };
    Ok((header("mcp-session-id"), body))
}

/// The JSON-RPC message with `"id":<id>` in a JSON or SSE body.
fn reply(body: &str, id: u32) -> Option<String> {
    let wanted = format!("\"id\":{id}");
    if body.trim_start().starts_with('{') {
        return body.contains(&wanted).then(|| body.trim().to_owned());
    }
    body.lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(str::trim)
        .find(|data| data.contains(&wanted))
        .map(str::to_owned)
}

/// Calls `tool` on the server in the runner's config; the JSON-RPC reply.
fn mcp_call(kind: &str, tool: &str) -> Result<String, String> {
    let config = mcp_config(kind).ok_or("no MCP config")?;
    let url = json_value(&config, "url").ok_or("no url in the config")?;
    let auth = json_value(&config, "Authorization").ok_or("no token in the config")?;
    let init = r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"core-agents-standin","version":"1"}}}"#;
    let (session, body) = post(&url, &auth, None, init)?;
    reply(&body, 0).ok_or("no answer to initialize")?;
    let session = session.as_deref();
    post(
        &url,
        &auth,
        session,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
    )?;
    let call = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"{}","arguments":{{}}}}}}"#,
        json_string(tool)
    );
    let (_, body) = post(&url, &auth, session, &call)?;
    reply(&body, 1).ok_or_else(|| format!("no answer to tools/call: {body}"))
}

/// Prints the result of `#!mcp-call` as the CLI's stream line.
fn print_mcp_call(out: &mut impl Write, tool: &str, kind: &str) {
    let result = mcp_call(kind, tool);
    let line = match (kind, &result) {
        ("opencode", Ok(text)) => format!(
            r#"{{"type":"tool_use","timestamp":1,"sessionID":"ses_standin","part":{{"type":"tool","id":"call_standin","tool":"utility_{tool}","state":{{"status":"completed","input":{{}},"output":"{}"}}}}}}"#,
            json_string(text)
        ),
        ("opencode", Err(why)) => format!(
            r#"{{"type":"error","timestamp":1,"sessionID":"ses_standin","error":{{"type":"mcp","message":"{}"}}}}"#,
            json_string(why)
        ),
        (_, Ok(text)) => format!(
            r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"toolu_standin","content":"{}","is_error":false}}]}},"session_id":"standin-session"}}"#,
            json_string(text)
        ),
        (_, Err(why)) => format!(
            r#"{{"type":"result","subtype":"error_during_execution","is_error":true,"result":"{}","session_id":"standin-session"}}"#,
            json_string(why)
        ),
    };
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
    if result.is_err() {
        std::process::exit(1);
    }
}

fn escape(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

fn dump(path: &str, stdin: &str) {
    let mut out = String::new();
    let cwd = std::env::current_dir().unwrap_or_default();
    out.push_str(&format!("cwd\t{}\n", escape(&cwd.to_string_lossy())));
    for arg in std::env::args_os().skip(1) {
        out.push_str(&format!("arg\t{}\n", escape(&arg.to_string_lossy())));
    }
    for (name, value) in std::env::vars_os() {
        out.push_str(&format!(
            "env\t{}={}\n",
            name.to_string_lossy(),
            escape(&value.to_string_lossy())
        ));
    }
    out.push_str(&format!("stdin\t{}\n", escape(stdin)));
    std::fs::write(path, out).expect("the dump file can be written");
}

fn child() -> ! {
    if let Some(path) = std::env::var_os("STANDIN_PID_FILE") {
        let _ = std::fs::write(path, std::process::id().to_string());
    }
    std::thread::sleep(Duration::from_secs(120));
    std::process::exit(0);
}

fn number(text: &str) -> u64 {
    text.trim().parse().unwrap_or(0)
}

fn main() {
    if std::env::var("STANDIN_ROLE").as_deref() == Ok("child") {
        child();
    }
    let mut stdin = String::new();
    let _ = std::io::stdin().read_to_string(&mut stdin);
    if let Ok(path) = std::env::var("STANDIN_DUMP") {
        dump(&path, &stdin);
    }
    let mut stdout = std::io::stdout();
    let mut stderr = std::io::stderr();
    if let Ok(path) = std::env::var("STANDIN_FIXTURE") {
        let fixture = std::fs::read_to_string(&path).expect("the fixture can be read");
        for line in fixture.lines() {
            let Some(directive) = line.strip_prefix("#!") else {
                let _ = writeln!(stdout, "{line}");
                let _ = stdout.flush();
                continue;
            };
            let (word, rest) = directive.split_once(' ').unwrap_or((directive, ""));
            match word {
                "sleep" => std::thread::sleep(Duration::from_millis(number(rest))),
                "hang" => std::thread::sleep(Duration::from_secs(3600)),
                "tick" => loop {
                    let _ = writeln!(stdout, "{{\"type\":\"tick\"}}");
                    let _ = stdout.flush();
                    std::thread::sleep(Duration::from_millis(number(rest).max(1)));
                },
                "stderr" => {
                    let _ = writeln!(stderr, "{rest}");
                }
                "stderr-bulk" => {
                    let bulk = "x".repeat(usize::try_from(number(rest)).unwrap_or(0));
                    let _ = stderr.write_all(bulk.as_bytes());
                    let _ = writeln!(stderr);
                }
                // Left running on purpose: the tests check the Job Object
                // ends it.
                #[allow(clippy::zombie_processes)]
                "spawn-child" => {
                    let exe = std::env::current_exe().expect("own path");
                    std::process::Command::new(exe)
                        .env("STANDIN_ROLE", "child")
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn()
                        .expect("the child starts");
                }
                "mcp-call" => {
                    let (tool, kind) = rest.split_once(' ').unwrap_or((rest, "opencode"));
                    print_mcp_call(&mut stdout, tool.trim(), kind.trim());
                }
                "exit" => std::process::exit(i32::try_from(number(rest)).unwrap_or(1)),
                _ => {
                    let _ = writeln!(stderr, "unknown directive {word}");
                }
            }
        }
    }
    let code = std::env::var("STANDIN_EXIT").map_or(0, |c| number(&c));
    std::process::exit(i32::try_from(code).unwrap_or(1));
}
