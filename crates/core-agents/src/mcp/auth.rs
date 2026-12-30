// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Bearer tokens: who a request comes from and how its calls wait.
//!
//! The app implements [`TokenAuth`] (one token for external MCP clients,
//! one per run, revocable); [`TokenTable`] is a ready implementation that
//! compares in constant time. Tokens never go to logs.

use std::sync::{Mutex, MutexGuard};

use subtle::ConstantTimeEq;

use crate::approval::WaitMode;
use crate::tool::Source;

/// Who a token belongs to, and how that caller's change tools wait.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// The caller (an external client or a run).
    pub source: Source,
    /// Interactive (wait for the user) or Queue (background runs).
    pub mode: WaitMode,
}

/// Resolves bearer tokens. Called on every request, so a token revoked
/// between two requests fails on the second, and every 250 ms while one of
/// its tool calls is in flight, so revoking a token also cancels its calls
/// (a change waiting for the user is then denied). Keep it cheap.
pub trait TokenAuth: Send + Sync {
    /// The session of `token`, or `None` if it is unknown or revoked.
    /// Implementations compare in constant time ([`constant_time_eq`]).
    fn resolve(&self, token: &str) -> Option<Session>;
}

/// Whether `a` and `b` are equal, in time that does not depend on where
/// they differ (only on their lengths).
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

/// Tokens and their sessions, in memory. Every lookup compares against
/// every token, in constant time each.
#[derive(Debug, Default)]
pub struct TokenTable {
    entries: Mutex<Vec<(String, Session)>>,
}

impl TokenTable {
    /// An empty table.
    pub fn new() -> Self {
        Self::default()
    }

    fn entries(&self) -> MutexGuard<'_, Vec<(String, Session)>> {
        self.entries.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Adds (or replaces) `token`.
    pub fn insert(&self, token: impl Into<String>, session: Session) {
        let token = token.into();
        let mut entries = self.entries();
        entries.retain(|(known, _)| !constant_time_eq(known, &token));
        entries.push((token, session));
    }

    /// Revokes `token`; `true` if it was known.
    pub fn revoke(&self, token: &str) -> bool {
        let mut entries = self.entries();
        let before = entries.len();
        entries.retain(|(known, _)| !constant_time_eq(known, token));
        entries.len() != before
    }
}

impl TokenAuth for TokenTable {
    fn resolve(&self, token: &str) -> Option<Session> {
        // No early exit: every entry is compared.
        let mut found = None;
        for (known, session) in self.entries().iter() {
            if constant_time_eq(known, token) && found.is_none() {
                found = Some(session.clone());
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> Session {
        Session {
            source: Source::External {
                client: "test".into(),
            },
            mode: WaitMode::Queue,
        }
    }

    #[test]
    fn tokens_resolve_until_revoked() {
        let table = TokenTable::new();
        table.insert("secret-1", session());
        assert_eq!(table.resolve("secret-1"), Some(session()));
        assert_eq!(table.resolve("secret-2"), None);
        assert_eq!(table.resolve("secret-"), None);
        assert_eq!(table.resolve(""), None);
        assert!(table.revoke("secret-1"));
        assert!(!table.revoke("secret-1"));
        assert_eq!(table.resolve("secret-1"), None);
    }

    #[test]
    fn constant_time_eq_compares_whole_strings() {
        assert!(constant_time_eq("abc", "abc"));
        assert!(!constant_time_eq("abc", "abd"));
        assert!(!constant_time_eq("abc", "abcd"));
        assert!(!constant_time_eq("", "a"));
    }
}
