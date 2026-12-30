// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! [`RunGuard`]: a run's own MCP token, alive exactly as long as the run.
//!
//! On start it adds a fresh random token to the [`TokenTable`] with the
//! run's session (`Source::Run`, interactive wait); on drop it revokes it.
//! Revoking also cancels the token's calls in flight, so a change still
//! waiting for the user is denied (ADR-002, as built in T1.9).

use std::sync::Arc;
use std::time::Duration;

use super::RunnerError;
use crate::approval::WaitMode;
use crate::ids::RunId;
use crate::mcp::{Session, TokenTable};
use crate::tool::{RunnerKind, Source};

/// Holds a run's MCP token; revokes it when dropped.
pub struct RunGuard {
    table: Arc<TokenTable>,
    token: String,
    session: Session,
}

impl std::fmt::Debug for RunGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunGuard")
            .field("token", &"<redacted>")
            .field("session", &self.session)
            .finish()
    }
}

/// 32 random bytes as 64 hex characters.
fn new_token() -> Result<String, RunnerError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|err| RunnerError::Start(format!("no random token could be made ({err})")))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

impl RunGuard {
    /// Issues a token for `run_id` driven by `runner`, whose change tools
    /// wait up to `approval_wait` for the user.
    pub fn issue(
        table: Arc<TokenTable>,
        run_id: RunId,
        runner: RunnerKind,
        approval_wait: Duration,
    ) -> Result<Self, RunnerError> {
        let token = new_token()?;
        let session = Session {
            source: Source::Run { run_id, runner },
            mode: WaitMode::Interactive {
                wait: approval_wait,
            },
        };
        table.insert(token.clone(), session.clone());
        Ok(Self {
            table,
            token,
            session,
        })
    }

    /// The token, for the runner's inline MCP config only.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// The session the token stands for.
    pub fn session(&self) -> &Session {
        &self.session
    }
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        self.table.revoke(&self.token);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::TokenAuth;

    #[test]
    fn the_token_lives_as_long_as_the_guard() {
        let table = Arc::new(TokenTable::new());
        let run_id = RunId::new();
        let guard = RunGuard::issue(
            table.clone(),
            run_id.clone(),
            RunnerKind::OpenCode,
            Duration::from_secs(600),
        )
        .unwrap();
        let token = guard.token().to_owned();
        assert_eq!(token.len(), 64);
        assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(
            table.resolve(&token),
            Some(Session {
                source: Source::Run {
                    run_id,
                    runner: RunnerKind::OpenCode
                },
                mode: WaitMode::Interactive {
                    wait: Duration::from_secs(600)
                },
            })
        );
        assert!(!format!("{guard:?}").contains(&token));
        drop(guard);
        assert_eq!(table.resolve(&token), None);
    }

    #[test]
    fn every_run_gets_its_own_token() {
        let table = Arc::new(TokenTable::new());
        let wait = Duration::from_secs(1);
        let a = RunGuard::issue(table.clone(), RunId::new(), RunnerKind::ClaudeCode, wait).unwrap();
        let b = RunGuard::issue(table.clone(), RunId::new(), RunnerKind::ClaudeCode, wait).unwrap();
        assert_ne!(a.token(), b.token());
        let b_token = b.token().to_owned();
        drop(a);
        assert!(table.resolve(&b_token).is_some());
    }
}
