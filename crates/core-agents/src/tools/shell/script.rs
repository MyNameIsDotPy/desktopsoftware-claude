// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The one line `run_command` writes to `powershell.exe -Command -`.
//!
//! Windows PowerShell 5.1 reading commands from stdin has two traps:
//!
//! - it runs stdin line by line, and a block that spans lines (`if (...) {`
//!   ... `}`) only runs when a blank line follows it; otherwise it and
//!   everything after it is silently skipped, and a blank line inside a
//!   block cuts it in two;
//! - it decodes stdin with the console's OEM code page, so any non-ASCII
//!   character arrives as `?`.
//!
//! So the approved text is not written as is. One ASCII-only line rebuilds
//! it character for character (printable ASCII in single-quoted literals
//! with `'` doubled, every other character as `[char]N`) and runs it as one
//! script with `[ScriptBlock]::Create`. What runs is exactly the approved
//! text; the line is only its transport, never shown and never on the
//! process command line. Output is switched to UTF-8 first so non-ASCII
//! output survives, and the exit code is the script's own `exit N`, else
//! the last program's non-zero exit code, else 1 when the script stopped
//! with a terminating error (`throw`), else 0. A non-terminating error
//! (`Write-Error`) shows in stderr but leaves the exit code alone.

/// The line for `command` (without the final newline).
pub(super) fn stdin_line(command: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut run = String::new();
    for unit in command.encode_utf16() {
        match unit {
            0x20..=0x7E => {
                if unit == u16::from(b'\'') {
                    run.push_str("''");
                } else {
                    run.push(char::from(unit as u8));
                }
            }
            _ => {
                if !run.is_empty() {
                    parts.push(format!("'{run}'"));
                    run.clear();
                }
                parts.push(format!("[char]{unit}"));
            }
        }
    }
    if !run.is_empty() || parts.is_empty() {
        parts.push(format!("'{run}'"));
    }
    format!(
        "[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false);\
         $global:LASTEXITCODE=0;\
         & ([ScriptBlock]::Create((-join @({})))); \
         $utilityOk=$?; \
         if ($LASTEXITCODE) {{ exit $LASTEXITCODE }}; \
         if (-not $utilityOk) {{ exit 1 }}; \
         exit 0",
        parts.join(",")
    )
}

/// The text [`stdin_line`] rebuilds, decoded back (tests only): proves the
/// transport loses nothing.
#[cfg(test)]
pub(super) fn rebuilt(line: &str) -> String {
    let start = line.find("@(").expect("the list") + 2;
    let end = line.find(")))); ").expect("the end");
    let list = &line[start..end];
    let mut units: Vec<u16> = Vec::new();
    let mut rest = list;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('\'') {
            // A literal: up to the next lone quote.
            let mut i = 0;
            let bytes = after.as_bytes();
            loop {
                if bytes[i] == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
                        units.push(u16::from(b'\''));
                        i += 2;
                        continue;
                    }
                    break;
                }
                units.push(u16::from(bytes[i]));
                i += 1;
            }
            rest = &after[i + 1..];
        } else if let Some(after) = rest.strip_prefix("[char]") {
            let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
            units.push(digits.parse().expect("a number"));
            rest = &after[digits.len()..];
        } else if let Some(after) = rest.strip_prefix(',') {
            rest = after;
        } else {
            panic!("unexpected text in the list: {rest}");
        }
    }
    String::from_utf16(&units).expect("valid UTF-16")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_is_ascii_and_rebuilds_the_exact_text() {
        for text in [
            "Get-ChildItem",
            "'single' \"double\" `backtick` $var $(1+1) ; | & > <",
            "if ($true) {\r\n\r\n  'multi'\n}\n\"after\"\n",
            "ñ é 日本 😀 \t tab",
            "''''",
            "x",
        ] {
            let line = stdin_line(text);
            assert!(line.is_ascii(), "{line}");
            assert!(!line.contains('\n') && !line.contains('\r'), "{line}");
            assert_eq!(rebuilt(&line), text);
        }
    }

    #[test]
    fn quotes_are_doubled_inside_literals() {
        let line = stdin_line("it's");
        assert!(line.contains("@('it''s')"), "{line}");
        let line = stdin_line("a\nb");
        assert!(line.contains("@('a',[char]10,'b')"), "{line}");
    }
}
