// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Command output, kept in two sizes (ADR-005a): the step's journal keeps
//! up to [`KEPT_STREAM_MAX`] of each stream for the History page, and the
//! agent is shown only the last [`AGENT_STREAM_MAX`] of each, so its tool
//! result stays small.

use serde_json::Value;

/// Most bytes of each output stream (stdout, stderr) kept in the journal.
pub const KEPT_STREAM_MAX: usize = 64 * 1024;

/// Most bytes of each output stream the agent is shown.
pub const AGENT_STREAM_MAX: usize = 8 * 1024;

/// The last `max` bytes of `text`, cut at a character boundary, and
/// whether anything was cut.
pub fn tail(text: &str, max: usize) -> (&str, bool) {
    if text.len() <= max {
        return (text, false);
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    (&text[start..], true)
}

/// What the agent is shown of a command step's journal data: the same
/// object with `stdout` and `stderr` cut to their last
/// [`AGENT_STREAM_MAX`] bytes; `stdoutTruncated` and `stderrTruncated` say
/// whether the agent's copy (or the journal's) misses the start.
pub fn agent_view(journal: &Value) -> Option<Value> {
    let mut view = journal.as_object()?.clone();
    for (stream, flag) in [("stdout", "stdoutTruncated"), ("stderr", "stderrTruncated")] {
        let Some(text) = view.get(stream).and_then(Value::as_str) else {
            continue;
        };
        let (kept, cut) = tail(text, AGENT_STREAM_MAX);
        let kept = kept.to_owned();
        let already = view.get(flag).and_then(Value::as_bool).unwrap_or(false);
        view.insert(stream.to_owned(), Value::String(kept));
        view.insert(flag.to_owned(), Value::Bool(already || cut));
    }
    Some(Value::Object(view))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tail_keeps_the_end_on_a_char_boundary() {
        assert_eq!(tail("short", 10), ("short", false));
        assert_eq!(tail("abcdef", 3), ("def", true));
        // "é" is two bytes; a cut inside it moves forward.
        assert_eq!(tail("aéb", 2), ("b", true));
        assert_eq!(tail("aéb", 3), ("éb", true));
    }

    #[test]
    fn the_agent_sees_the_last_8_kb_of_each_stream() {
        let long = format!("start{}", "x".repeat(20_000));
        let journal = json!({
            "exitCode": 1,
            "stdout": long,
            "stderr": "warning\n",
            "stdoutTruncated": false,
            "stderrTruncated": true,
        });
        let view = agent_view(&journal).unwrap();
        assert_eq!(view["exitCode"], 1);
        assert_eq!(view["stdout"].as_str().unwrap().len(), AGENT_STREAM_MAX);
        assert!(!view["stdout"].as_str().unwrap().contains("start"));
        assert_eq!(view["stdoutTruncated"], true);
        assert_eq!(view["stderr"], "warning\n");
        // The journal's own cut is kept.
        assert_eq!(view["stderrTruncated"], true);
        assert!(agent_view(&json!("text")).is_none());
    }
}
