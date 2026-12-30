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
//! - exits with `STANDIN_EXIT` (default 0).

use std::io::{Read, Write};
use std::time::Duration;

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
