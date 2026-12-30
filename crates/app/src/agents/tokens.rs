// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Bearer tokens for the MCP server (ADR-002, security.md).
//!
//! - The **external** token, for MCP clients the user starts in a terminal,
//!   lives in `<data>/agents.token`: 32 random bytes as 64 hex characters,
//!   made on first start and replaced only when the user rotates it.
//! - **Per-run** tokens are issued in memory for runs the app starts
//!   (task T2.2) and revoked when the run ends.
//!
//! [`AgentTokens`] is the server's [`TokenAuth`]. Tokens are compared in
//! constant time and never written to logs; the only way the external
//! token leaves this module is [`AgentTokens::external`], used by the
//! `agents_connection_info` command.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use core_agents::approval::WaitMode;
use core_agents::mcp::{Session, TokenAuth, TokenTable, constant_time_eq};
use core_agents::{RunId, RunnerKind, Source};

/// The token file in the app's data folder.
pub const TOKEN_FILE: &str = "agents.token";

/// The client name external MCP sessions are recorded under (actor
/// `mcp:mcp`).
pub const EXTERNAL_CLIENT: &str = "mcp";

/// How many random bytes a token has.
const TOKEN_BYTES: usize = 32;

/// A new random token: 32 bytes from the system's generator, as lower-case
/// hex.
pub fn new_token() -> Result<String, String> {
    let mut bytes = [0u8; TOKEN_BYTES];
    getrandom::fill(&mut bytes)
        .map_err(|error| format!("No random token could be made: {error}."))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Whether `text` has the form of a token: 64 lower-case hex characters.
pub fn is_token(text: &str) -> bool {
    text.len() == TOKEN_BYTES * 2 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The token stored at `path`, made and stored first if there is none or
/// the stored one is damaged. A file that exists but can't be read is an
/// error: it is not replaced, so a passing lock doesn't disconnect every
/// client.
pub fn load_or_create(path: &Path) -> Result<String, String> {
    match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<String>(&bytes) {
            Ok(token) if is_token(&token) => {
                // Files from before the access list was set get it now.
                restrict(path);
                return Ok(token);
            }
            _ => tracing::warn!("the MCP token file was not valid; making a new token"),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("The MCP token could not be read: {error}.")),
    }
    let token = new_token()?;
    write_token(path, &token)?;
    Ok(token)
}

/// Stores `token` at `path`, all or nothing.
pub fn write_token(path: &Path, token: &str) -> Result<(), String> {
    crate::store::write(path, &token)
        .map_err(|error| format!("The MCP token could not be saved: {error}."))?;
    // The rename gave the file its folder's access list; narrow it again.
    restrict(path);
    Ok(())
}

/// Gives the token file a user-only access list; a failure is logged (the
/// token is still usable) and never stops the app.
fn restrict(path: &Path) {
    if let Err(error) = super::acl::restrict_to_current_user(path) {
        tracing::warn!(%error, "the MCP token file could not be limited to the current user");
    }
}

/// The per-client token file in the app's data folder.
pub const CLIENTS_FILE: &str = "agents.clients.json";

/// The stored client tokens (`client name -> token`); a missing or damaged
/// file, or an entry that isn't a token, counts as none.
pub fn load_clients(path: &Path) -> HashMap<String, String> {
    let Ok(bytes) = std::fs::read(path) else {
        return HashMap::new();
    };
    let mut clients: HashMap<String, String> = serde_json::from_slice(&bytes).unwrap_or_default();
    clients.retain(|_, token| is_token(token));
    if !clients.is_empty() {
        restrict(path);
    }
    clients
}

/// Stores the client tokens at `path`, all or nothing, user-only.
pub fn write_clients(path: &Path, clients: &HashMap<String, String>) -> Result<(), String> {
    crate::store::write(path, clients)
        .map_err(|error| format!("The client tokens could not be saved: {error}."))?;
    restrict(path);
    Ok(())
}

/// How long the external client's changes wait for the user, read when
/// each request arrives (so a changed setting counts at once).
pub type WaitSetting = Arc<dyn Fn() -> Duration + Send + Sync>;

/// Every token the MCP server accepts.
pub struct AgentTokens {
    table: TokenTable,
    external: Mutex<Option<String>>,
    /// One token per connected client (`claude-code`, `opencode`).
    clients: Mutex<HashMap<String, String>>,
    wait: WaitSetting,
}

impl std::fmt::Debug for AgentTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the tokens themselves.
        f.debug_struct("AgentTokens").finish_non_exhaustive()
    }
}

impl AgentTokens {
    /// Tokens with `external` for terminal clients (none if it could not
    /// be loaded: then no external client can connect).
    pub fn new(external: Option<String>, wait: WaitSetting) -> Self {
        let tokens = Self {
            table: TokenTable::new(),
            external: Mutex::new(None),
            clients: Mutex::new(HashMap::new()),
            wait,
        };
        if let Some(token) = external {
            tokens.replace_external(token);
        }
        tokens
    }

    fn external_slot(&self) -> MutexGuard<'_, Option<String>> {
        self.external.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn external_session(&self) -> Session {
        self.client_session(EXTERNAL_CLIENT)
    }

    fn client_session(&self, client: &str) -> Session {
        Session {
            source: Source::External {
                client: client.into(),
            },
            mode: WaitMode::Interactive {
                wait: (self.wait)(),
            },
        }
    }

    fn client_slots(&self) -> MutexGuard<'_, HashMap<String, String>> {
        self.clients.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Makes `token` the token of client `client` (actor `mcp:<client>`);
    /// its old token is revoked at once.
    pub fn set_client(&self, client: &str, token: String) {
        let mut slots = self.client_slots();
        if let Some(old) = slots.remove(client) {
            self.table.revoke(&old);
        }
        self.table
            .insert(token.clone(), self.client_session(client));
        slots.insert(client.to_string(), token);
    }

    /// Revokes the token of `client`; `true` if it had one.
    pub fn remove_client(&self, client: &str) -> bool {
        match self.client_slots().remove(client) {
            Some(token) => {
                self.table.revoke(&token);
                true
            }
            None => false,
        }
    }

    /// The token of `client` (**a secret**).
    pub fn client(&self, client: &str) -> Option<String> {
        self.client_slots().get(client).cloned()
    }

    /// Every client token, for storing (**secrets**).
    pub fn clients(&self) -> HashMap<String, String> {
        self.client_slots().clone()
    }

    /// Whether there is an external token.
    pub fn has_external(&self) -> bool {
        self.external_slot().is_some()
    }

    /// The external token: **the secret**, for the Connect page only.
    pub fn external(&self) -> Option<String> {
        self.external_slot().clone()
    }

    /// Makes `token` the external token; the old one is revoked at once.
    pub fn replace_external(&self, token: String) {
        let mut slot = self.external_slot();
        if let Some(old) = slot.take() {
            self.table.revoke(&old);
        }
        self.table.insert(token.clone(), self.external_session());
        *slot = Some(token);
    }

    /// A new token for run `run_id` driven by `runner`, whose changes wait
    /// in `mode`. Revoke it with [`AgentTokens::revoke`] when the run ends.
    pub fn issue_run_token(
        &self,
        run_id: RunId,
        runner: RunnerKind,
        mode: WaitMode,
    ) -> Result<String, String> {
        let token = new_token()?;
        self.table.insert(
            token.clone(),
            Session {
                source: Source::Run { run_id, runner },
                mode,
            },
        );
        Ok(token)
    }

    /// Revokes a run's token; `true` if it was known. The external token
    /// is not revoked this way: it is replaced by rotating it.
    pub fn revoke(&self, token: &str) -> bool {
        let is_external = self
            .external_slot()
            .as_deref()
            .is_some_and(|external| constant_time_eq(external, token));
        let is_client = self
            .client_slots()
            .values()
            .any(|known| constant_time_eq(known, token));
        if is_external || is_client {
            return false;
        }
        self.table.revoke(token)
    }
}

impl TokenAuth for AgentTokens {
    fn resolve(&self, token: &str) -> Option<Session> {
        let session = self.table.resolve(token)?;
        // An external client's wait follows the setting as it is now.
        match (&session.source, session.mode) {
            (Source::External { client }, WaitMode::Interactive { .. }) => {
                Some(self.client_session(client))
            }
            _ => Some(session),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    fn minutes(cell: Arc<AtomicU64>) -> WaitSetting {
        Arc::new(move || Duration::from_secs(cell.load(Ordering::SeqCst) * 60))
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let folder =
            std::env::temp_dir().join(format!("app-agents-token-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn tokens_are_64_random_hex_characters() {
        let a = new_token().unwrap();
        let b = new_token().unwrap();
        assert!(is_token(&a));
        assert_ne!(a, b);
        assert!(!is_token(&a[1..]));
        assert!(!is_token(&a.to_uppercase()));
        assert!(!is_token(&format!("{}g", &a[1..])));
    }

    #[test]
    fn the_token_file_is_made_once_and_kept() {
        let folder = scratch("file");
        let path = folder.join(TOKEN_FILE);
        let first = load_or_create(&path).unwrap();
        assert!(path.is_file());
        assert_eq!(load_or_create(&path).unwrap(), first);
        // A damaged file is replaced.
        std::fs::write(&path, "\"short\"").unwrap();
        let replaced = load_or_create(&path).unwrap();
        assert!(is_token(&replaced));
        assert_ne!(replaced, first);
        std::fs::write(&path, "not json").unwrap();
        assert!(is_token(&load_or_create(&path).unwrap()));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn the_external_token_resolves_with_the_current_wait() {
        let wait = Arc::new(AtomicU64::new(10));
        let tokens = AgentTokens::new(Some("a".repeat(64)), minutes(wait.clone()));
        let session = tokens.resolve(&"a".repeat(64)).unwrap();
        assert_eq!(
            session.source,
            Source::External {
                client: "mcp".into()
            }
        );
        assert_eq!(session.source.actor(), "mcp:mcp");
        assert_eq!(
            session.mode,
            WaitMode::Interactive {
                wait: Duration::from_secs(600)
            }
        );
        wait.store(3, Ordering::SeqCst);
        assert_eq!(
            tokens.resolve(&"a".repeat(64)).unwrap().mode,
            WaitMode::Interactive {
                wait: Duration::from_secs(180)
            }
        );
        assert!(tokens.resolve(&"b".repeat(64)).is_none());
        assert!(tokens.resolve("").is_none());
    }

    #[test]
    fn rotating_revokes_the_old_token() {
        let tokens = AgentTokens::new(Some("a".repeat(64)), minutes(Arc::default()));
        tokens.replace_external("b".repeat(64));
        assert!(tokens.resolve(&"a".repeat(64)).is_none());
        assert!(tokens.resolve(&"b".repeat(64)).is_some());
        assert_eq!(tokens.external(), Some("b".repeat(64)));
    }

    #[test]
    fn no_external_token_means_no_external_client() {
        let tokens = AgentTokens::new(None, minutes(Arc::default()));
        assert!(!tokens.has_external());
        assert!(tokens.resolve("").is_none());
        assert_eq!(tokens.external(), None);
    }

    #[test]
    fn run_tokens_resolve_until_revoked() {
        let tokens = AgentTokens::new(Some("a".repeat(64)), minutes(Arc::default()));
        let run = RunId::new();
        let token = tokens
            .issue_run_token(run.clone(), RunnerKind::Ollama, WaitMode::Queue)
            .unwrap();
        assert!(is_token(&token));
        let session = tokens.resolve(&token).unwrap();
        assert_eq!(
            session.source,
            Source::Run {
                run_id: run,
                runner: RunnerKind::Ollama
            }
        );
        assert_eq!(session.mode, WaitMode::Queue);
        assert!(tokens.revoke(&token));
        assert!(tokens.resolve(&token).is_none());
        assert!(!tokens.revoke(&token));
        // The external token is never revoked this way.
        assert!(!tokens.revoke(&"a".repeat(64)));
        assert!(tokens.resolve(&"a".repeat(64)).is_some());
    }

    #[test]
    fn each_client_has_its_own_revocable_token() {
        let wait = Arc::new(AtomicU64::new(10));
        let tokens = AgentTokens::new(Some("a".repeat(64)), minutes(wait.clone()));
        tokens.set_client("claude-code", "b".repeat(64));
        tokens.set_client("opencode", "c".repeat(64));
        let claude = tokens.resolve(&"b".repeat(64)).unwrap();
        assert_eq!(claude.source.actor(), "mcp:claude-code");
        wait.store(2, Ordering::SeqCst);
        assert_eq!(
            tokens.resolve(&"c".repeat(64)).unwrap(),
            Session {
                source: Source::External {
                    client: "opencode".into()
                },
                mode: WaitMode::Interactive {
                    wait: Duration::from_secs(120)
                }
            }
        );
        // Not revocable as a run token.
        assert!(!tokens.revoke(&"b".repeat(64)));
        // A new token replaces the old one.
        tokens.set_client("claude-code", "d".repeat(64));
        assert!(tokens.resolve(&"b".repeat(64)).is_none());
        assert_eq!(tokens.client("claude-code"), Some("d".repeat(64)));
        assert!(tokens.remove_client("claude-code"));
        assert!(tokens.resolve(&"d".repeat(64)).is_none());
        assert!(!tokens.remove_client("claude-code"));
        // The others keep working.
        assert!(tokens.resolve(&"c".repeat(64)).is_some());
        assert_eq!(
            tokens.resolve(&"a".repeat(64)).unwrap().source.actor(),
            "mcp:mcp"
        );
    }

    #[test]
    fn client_tokens_are_stored_and_read_back() {
        let folder = scratch("clients");
        let path = folder.join(CLIENTS_FILE);
        assert!(load_clients(&path).is_empty());
        let mut clients = HashMap::new();
        clients.insert("opencode".to_string(), "e".repeat(64));
        write_clients(&path, &clients).unwrap();
        assert_eq!(load_clients(&path), clients);
        std::fs::write(&path, r#"{"opencode":"short"}"#).unwrap();
        assert!(load_clients(&path).is_empty());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn debug_output_shows_no_token() {
        let tokens = AgentTokens::new(Some("a".repeat(64)), minutes(Arc::default()));
        assert!(!format!("{tokens:?}").contains("aaaa"));
    }
}
