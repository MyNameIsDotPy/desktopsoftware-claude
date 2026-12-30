// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Small text helpers for summaries and bounded results.

/// `bytes` as a short human size: `512 B`, `1.5 KB`, `3.2 GB`.
pub(super) fn bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// `text` cut to at most `max` characters, with `...` when cut.
pub(super) fn cut(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let kept: String = text.chars().take(max.saturating_sub(3)).collect();
    format!("{}...", kept.trim_end())
}

/// `count` followed by `one` or `many`: `1 entry`, `3 entries`.
pub(super) fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// A value rounded to one decimal, so JSON carries no float noise.
pub(super) fn round1(value: f32) -> f64 {
    (f64::from(value) * 10.0).round() / 10.0
}

/// The most bytes of JSON one tool call returns (ADR-015: the Ollama loop
/// caps tool output at 16 KB per call).
pub const MAX_OUTPUT: usize = 16 * 1024;

/// Bytes of JSON a tool's list may use, leaving room for its counts,
/// flags and the summary under [`MAX_OUTPUT`].
pub(super) const LIST_BUDGET: usize = 12 * 1024;

/// The first items, at most `limit` of them and at most `budget` bytes of
/// JSON in all, so a list of long entries can't overflow [`MAX_OUTPUT`].
/// The caller compares the length with the input's to set `truncated`.
pub(super) fn take_within<T: serde::Serialize>(
    items: impl IntoIterator<Item = T>,
    limit: usize,
    budget: usize,
) -> Vec<T> {
    let mut used = 0;
    let mut kept = Vec::new();
    for item in items.into_iter().take(limit) {
        // The comma between entries counts too.
        let size = serde_json::to_vec(&item).map_or(budget, |json| json.len()) + 1;
        if used + size > budget {
            break;
        }
        used += size;
        kept.push(item);
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_like_the_app() {
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(1023), "1023 B");
        assert_eq!(bytes(1536), "1.5 KB");
        assert_eq!(bytes(3 * 1024 * 1024 * 1024), "3.0 GB");
        assert_eq!(bytes(u64::MAX), "16384.0 PB");
    }

    #[test]
    fn cuts_on_characters_not_bytes() {
        assert_eq!(cut(" short ", 10), "short");
        assert_eq!(cut("abcdefghijkl", 8), "abcde...");
        let accents = "é".repeat(20);
        assert_eq!(cut(&accents, 5).chars().count(), 5);
    }

    #[test]
    fn lists_stop_at_the_limit_or_the_budget() {
        let items: Vec<String> = (0..100).map(|i| format!("{i:08}")).collect();
        // Each item is 10 bytes of JSON plus a comma.
        assert_eq!(take_within(items.clone(), 5, 10_000).len(), 5);
        assert_eq!(take_within(items.clone(), 100, 55).len(), 5);
        assert_eq!(take_within(items.clone(), 100, 54).len(), 4);
        let huge = vec!["x".repeat(20_000)];
        assert!(take_within(huge, 10, LIST_BUDGET).is_empty());
    }

    #[test]
    fn plurals_and_rounding() {
        assert_eq!(plural(1, "entry", "entries"), "1 entry");
        assert_eq!(plural(0, "entry", "entries"), "0 entries");
        assert_eq!(round1(12.345), 12.3);
    }
}
