// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Connects Claude Code and OpenCode to the MCP server (task T1.12).
//!
//! Each client gets its own token (actor `mcp:claude-code`,
//! `mcp:opencode`), stored user-only in `<data>/agents.clients.json` and
//! revoked when it is disconnected. The work itself is in
//! `core_agents::connect`: `claude mcp add/remove` for Claude Code (argv,
//! never a shell, never `claude -p`) and a merge into `opencode.json` for
//! OpenCode.
//!
//! When the server starts on another port than a connected client uses
//! (the configured port was taken), [`Connections::rewrite_urls`] points
//! that client at the new URL with its existing token.
//!
//! Commands: `agents_clients`, `agents_connect(client)`,
//! `agents_disconnect(client)`; each connect and disconnect is audited with
//! actor `user`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use core_agents::connect::claude::{self, Configured};
use core_agents::connect::{self as core_connect, ClientKind, LiveRunner, Runner, opencode};
use core_model::{AuditOutcome, Privilege};
use serde::Serialize;
use tauri::{Manager, State};

use super::AgentsState;
use super::tokens::{self, AgentTokens};
use crate::audit::AuditService;

/// Finds a client's program.
pub type Locate = Arc<dyn Fn(ClientKind) -> Option<PathBuf> + Send + Sync>;
/// Finds OpenCode's config file, given the runner and the program.
pub type ConfigPath = Arc<dyn Fn(&dyn Runner, Option<&Path>) -> Option<PathBuf> + Send + Sync>;

/// One client, for the Connections card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientView {
    /// `claudeCode` or `openCode`.
    pub client: ClientKind,
    /// `Claude Code` or `OpenCode`.
    pub title: &'static str,
    /// Whether the program was found on PATH.
    pub installed: bool,
    /// Where it was found.
    pub path: Option<String>,
    /// What `--version` printed.
    pub version: Option<String>,
    /// Whether the `utility` server is configured in the client.
    pub connected: bool,
    /// The URL the client is configured with.
    pub url: Option<String>,
    /// Whether that URL is the server's URL now.
    pub url_matches: bool,
    /// OpenCode's config file.
    pub config_path: Option<String>,
    /// Why the last connect or disconnect failed.
    pub last_error: Option<String>,
}

/// The client connections of the app.
pub struct Connections {
    runner: Arc<dyn Runner>,
    clients_path: PathBuf,
    locate: Locate,
    config_path: ConfigPath,
    last_error: Mutex<HashMap<ClientKind, String>>,
    /// One connect, disconnect or rewrite at a time.
    busy: Mutex<()>,
}

impl std::fmt::Debug for Connections {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connections").finish_non_exhaustive()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

impl Connections {
    /// Connections with `runner`, client tokens stored at `clients_path`,
    /// programs found by `locate` and OpenCode's config by `config_path`.
    pub fn new(
        runner: Arc<dyn Runner>,
        clients_path: PathBuf,
        locate: Locate,
        config_path: ConfigPath,
    ) -> Self {
        Self {
            runner,
            clients_path,
            locate,
            config_path,
            last_error: Mutex::new(HashMap::new()),
            busy: Mutex::new(()),
        }
    }

    /// The real programs on PATH and the real config files.
    pub fn live(clients_path: PathBuf) -> Self {
        Self::new(
            Arc::new(LiveRunner),
            clients_path,
            Arc::new(|kind| core_connect::find_program(kind.program())),
            Arc::new(|runner, program| opencode::config_path(runner, program)),
        )
    }

    /// Loads the stored client tokens into `tokens`.
    pub fn load_tokens(&self, tokens: &AgentTokens) {
        for (client, token) in tokens::load_clients(&self.clients_path) {
            if ClientKind::parse(&client).is_some() {
                tokens.set_client(&client, token);
            }
        }
    }

    fn save_tokens(&self, tokens: &AgentTokens) -> Result<(), String> {
        tokens::write_clients(&self.clients_path, &tokens.clients())
    }

    fn opencode_config(&self, program: Option<&Path>) -> Result<PathBuf, String> {
        (self.config_path)(self.runner.as_ref(), program)
            .ok_or_else(|| "OpenCode's config folder could not be found.".to_string())
    }

    /// Whether `kind` has `utility` configured, and the URL.
    fn configured(
        &self,
        kind: ClientKind,
        program: Option<&Path>,
    ) -> Result<(bool, Option<String>, Option<PathBuf>), String> {
        match kind {
            ClientKind::ClaudeCode => {
                let Some(program) = program else {
                    return Ok((false, None, None));
                };
                Ok(match claude::configured(self.runner.as_ref(), program)? {
                    Configured::No => (false, None, None),
                    Configured::Yes(url) => (true, url, None),
                })
            }
            ClientKind::OpenCode => {
                let path = self.opencode_config(program)?;
                let url = opencode::read_configured(&path)?;
                Ok((url.is_some(), url, Some(path)))
            }
        }
    }

    /// What is known about `kind` now; `server_url` is the server's URL
    /// while it runs.
    pub fn view(&self, kind: ClientKind, server_url: Option<&str>) -> ClientView {
        let program = (self.locate)(kind);
        let version = program
            .as_deref()
            .and_then(|program| core_connect::version(self.runner.as_ref(), program));
        let (connected, url, config_path, error) = match self.configured(kind, program.as_deref()) {
            Ok((connected, url, path)) => (connected, url, path, None),
            Err(error) => (false, None, None, Some(error)),
        };
        let last_error = error.or_else(|| lock(&self.last_error).get(&kind).cloned());
        ClientView {
            client: kind,
            title: kind.title(),
            installed: program.is_some(),
            path: program.as_ref().map(|p| p.display().to_string()),
            version,
            connected,
            url_matches: connected && url.is_some() && url.as_deref() == server_url,
            url,
            config_path: config_path.map(|p| p.display().to_string()),
            last_error,
        }
    }

    fn write_config(
        &self,
        kind: ClientKind,
        program: Option<&Path>,
        url: &str,
        token: &str,
    ) -> Result<(), String> {
        match kind {
            ClientKind::ClaudeCode => {
                let program = program
                    .ok_or("Claude Code is not installed (claude was not found on PATH).")?;
                claude::connect(self.runner.as_ref(), program, url, token)
            }
            ClientKind::OpenCode => {
                if program.is_none() {
                    return Err(
                        "OpenCode is not installed (opencode was not found on PATH).".into(),
                    );
                }
                opencode::connect_file(&self.opencode_config(program)?, url, token)
            }
        }
    }

    fn remember(&self, kind: ClientKind, result: &Result<(), String>) {
        let mut errors = lock(&self.last_error);
        match result {
            Ok(()) => errors.remove(&kind),
            Err(error) => errors.insert(kind, error.clone()),
        };
    }

    /// Configures `kind` with `url` and a new token of its own; the old
    /// token is revoked once the client has the new one.
    pub fn connect(&self, kind: ClientKind, url: &str, tokens: &AgentTokens) -> Result<(), String> {
        let _busy = lock(&self.busy);
        let program = (self.locate)(kind);
        let result = tokens::new_token().and_then(|token| {
            self.write_config(kind, program.as_deref(), url, &token)?;
            tokens.set_client(kind.name(), token);
            self.save_tokens(tokens)
        });
        self.remember(kind, &result);
        result
    }

    /// Removes `utility` from `kind` and revokes its token (also when the
    /// client's config could not be changed: the token stops working
    /// either way).
    pub fn disconnect(&self, kind: ClientKind, tokens: &AgentTokens) -> Result<(), String> {
        let _busy = lock(&self.busy);
        let program = (self.locate)(kind);
        let removed = match kind {
            ClientKind::ClaudeCode => match program.as_deref() {
                Some(program) => claude::remove(self.runner.as_ref(), program),
                None => Ok(()),
            },
            ClientKind::OpenCode => self
                .opencode_config(program.as_deref())
                .and_then(|path| opencode::disconnect_file(&path)),
        };
        tokens.remove_client(kind.name());
        let result = removed.and_then(|()| self.save_tokens(tokens));
        self.remember(kind, &result);
        result
    }

    /// Points every client the app connected (it has a token) and whose
    /// configured URL differs at `url`, with its existing token. Returns the
    /// clients rewritten.
    pub fn rewrite_urls(&self, url: &str, tokens: &AgentTokens) -> Vec<ClientKind> {
        let _busy = lock(&self.busy);
        let mut rewritten = Vec::new();
        for kind in ClientKind::ALL {
            let Some(token) = tokens.client(kind.name()) else {
                continue;
            };
            let program = (self.locate)(kind);
            let Ok((true, configured, _)) = self.configured(kind, program.as_deref()) else {
                continue;
            };
            if configured.as_deref() == Some(url) {
                continue;
            }
            let result = self.write_config(kind, program.as_deref(), url, &token);
            if result.is_ok() {
                tracing::info!(
                    client = kind.name(),
                    "MCP client moved to the server's new port"
                );
                rewritten.push(kind);
            } else {
                tracing::warn!(
                    client = kind.name(),
                    "MCP client could not be moved to the server's new port"
                );
            }
            self.remember(kind, &result);
        }
        rewritten
    }
}

/// A client name from the frontend.
pub fn parse_client(raw: &str) -> Result<ClientKind, String> {
    ClientKind::parse(raw).ok_or_else(|| {
        "That is not a client the app can connect (claudeCode or openCode).".to_string()
    })
}

fn audit(app: &tauri::AppHandle, operation: &str, kind: ClientKind, result: &Result<(), String>) {
    if let Some(audit) = app.try_state::<AuditService>() {
        audit.record(
            operation,
            "end",
            "user",
            Privilege::Standard,
            if result.is_ok() {
                AuditOutcome::Success
            } else {
                AuditOutcome::Failure
            },
            audit.hash_path(kind.name()),
            "medium",
            match result {
                Ok(()) => format!(
                    "{} {}",
                    kind.title(),
                    if operation.ends_with("disconnect") {
                        "disconnected"
                    } else {
                        "connected"
                    }
                ),
                Err(error) => error.clone(),
            },
        );
    }
}

/// Claude Code and OpenCode: installed, version, connected, URL.
#[tauri::command]
pub async fn agents_clients(state: State<'_, AgentsState>) -> Result<Vec<ClientView>, String> {
    let agents = state.get()?;
    crate::jobs::blocking(move || {
        let url = agents.server_status().url;
        Ok(ClientKind::ALL
            .iter()
            .map(|kind| agents.connections().view(*kind, url.as_deref()))
            .collect())
    })
    .await
}

/// Connects a client to the running server with a token of its own.
#[tauri::command]
pub async fn agents_connect(
    app: tauri::AppHandle,
    state: State<'_, AgentsState>,
    client: String,
) -> Result<ClientView, String> {
    let kind = parse_client(&client)?;
    let agents = state.get()?;
    crate::jobs::blocking(move || {
        let url = agents
            .server_status()
            .url
            .ok_or("Start the MCP server first: a client is connected to its address.")?;
        let result = agents.connections().connect(kind, &url, agents.tokens());
        audit(&app, "agents.connect", kind, &result);
        result?;
        Ok(agents.connections().view(kind, Some(&url)))
    })
    .await
}

/// Disconnects a client and revokes its token.
#[tauri::command]
pub async fn agents_disconnect(
    app: tauri::AppHandle,
    state: State<'_, AgentsState>,
    client: String,
) -> Result<ClientView, String> {
    let kind = parse_client(&client)?;
    let agents = state.get()?;
    crate::jobs::blocking(move || {
        let result = agents.connections().disconnect(kind, agents.tokens());
        audit(&app, "agents.disconnect", kind, &result);
        result?;
        Ok(agents
            .connections()
            .view(kind, agents.server_status().url.as_deref()))
    })
    .await
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use core_agents::connect::Output;
    use core_agents::mcp::TokenAuth;

    use super::*;

    const OLD: &str = "http://127.0.0.1:47615/mcp";
    const NEW: &str = "http://127.0.0.1:47616/mcp";

    /// A fake `claude`: keeps the configured URL and token, records argv.
    #[derive(Default)]
    struct FakeClaude {
        calls: Mutex<Vec<Vec<String>>>,
        entry: Mutex<Option<(String, String)>>,
    }

    impl Runner for FakeClaude {
        fn run(&self, program: &Path, args: &[String], _: Duration) -> Result<Output, String> {
            self.calls.lock().unwrap().push(args.to_vec());
            let ok = |stdout: String| {
                Ok(Output {
                    code: Some(0),
                    stdout,
                    stderr: String::new(),
                })
            };
            if program.ends_with("opencode.cmd") {
                return ok(String::new());
            }
            match args.get(1).map(String::as_str) {
                Some("get") => match &*self.entry.lock().unwrap() {
                    Some((url, _)) => ok(format!("utility:\n  URL: {url}\n")),
                    None => Ok(Output {
                        code: Some(1),
                        stdout: String::new(),
                        stderr: "No MCP server found".into(),
                    }),
                },
                Some("remove") => {
                    *self.entry.lock().unwrap() = None;
                    ok("Removed".into())
                }
                Some("add") => {
                    let token = args[9]
                        .trim_start_matches("Authorization: Bearer ")
                        .to_string();
                    *self.entry.lock().unwrap() = Some((args[7].clone(), token));
                    ok("Added".into())
                }
                _ if args == ["--version"] => ok("2.1.330 (Claude Code)\n".into()),
                _ => ok(String::new()),
            }
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let folder =
            std::env::temp_dir().join(format!("app-agents-connect-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn setup(folder: &Path) -> (Connections, Arc<FakeClaude>, AgentTokens) {
        let fake = Arc::new(FakeClaude::default());
        let config = folder.join("opencode").join("opencode.json");
        let connections = Connections::new(
            fake.clone(),
            folder.join(tokens::CLIENTS_FILE),
            Arc::new(|kind| {
                Some(PathBuf::from(match kind {
                    ClientKind::ClaudeCode => "C:\\bin\\claude.exe",
                    ClientKind::OpenCode => "C:\\bin\\opencode.cmd",
                }))
            }),
            Arc::new(move |_, _| Some(config.clone())),
        );
        let tokens = AgentTokens::new(Some("a".repeat(64)), Arc::new(|| Duration::from_secs(600)));
        (connections, fake, tokens)
    }

    #[test]
    fn connecting_gives_each_client_its_own_token() {
        let folder = scratch("connect");
        let (connections, fake, tokens) = setup(&folder);
        connections
            .connect(ClientKind::ClaudeCode, OLD, &tokens)
            .unwrap();
        connections
            .connect(ClientKind::OpenCode, OLD, &tokens)
            .unwrap();
        let claude_token = tokens.client("claude-code").unwrap();
        let opencode_token = tokens.client("opencode").unwrap();
        assert_ne!(claude_token, opencode_token);
        assert_eq!(
            tokens.resolve(&claude_token).unwrap().source.actor(),
            "mcp:claude-code"
        );
        assert_eq!(
            tokens.resolve(&opencode_token).unwrap().source.actor(),
            "mcp:opencode"
        );
        assert_eq!(
            fake.entry.lock().unwrap().clone(),
            Some((OLD.to_string(), claude_token.clone()))
        );
        // Stored for the next start.
        assert_eq!(
            tokens::load_clients(&folder.join(tokens::CLIENTS_FILE)).len(),
            2
        );
        let view = connections.view(ClientKind::OpenCode, Some(OLD));
        assert!(view.connected && view.url_matches && view.installed);
        let view = connections.view(ClientKind::ClaudeCode, Some(OLD));
        assert_eq!(view.version.as_deref(), Some("2.1.330 (Claude Code)"));
        assert!(view.connected && view.url_matches);

        // Disconnecting revokes only that client's token.
        connections
            .disconnect(ClientKind::ClaudeCode, &tokens)
            .unwrap();
        assert!(tokens.resolve(&claude_token).is_none());
        assert!(tokens.resolve(&opencode_token).is_some());
        assert!(fake.entry.lock().unwrap().is_none());
        assert!(
            !connections
                .view(ClientKind::ClaudeCode, Some(OLD))
                .connected
        );
        let stored = tokens::load_clients(&folder.join(tokens::CLIENTS_FILE));
        assert_eq!(stored.keys().collect::<Vec<_>>(), vec!["opencode"]);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_new_port_moves_connected_clients_with_their_tokens() {
        let folder = scratch("rewrite");
        let (connections, fake, tokens) = setup(&folder);
        connections
            .connect(ClientKind::ClaudeCode, OLD, &tokens)
            .unwrap();
        connections
            .connect(ClientKind::OpenCode, OLD, &tokens)
            .unwrap();
        let claude_token = tokens.client("claude-code").unwrap();
        assert!(
            connections.rewrite_urls(OLD, &tokens).is_empty(),
            "nothing to do on the same port"
        );
        let moved = connections.rewrite_urls(NEW, &tokens);
        assert_eq!(moved, vec![ClientKind::ClaudeCode, ClientKind::OpenCode]);
        assert_eq!(
            fake.entry.lock().unwrap().clone(),
            Some((NEW.to_string(), claude_token.clone()))
        );
        let config = folder.join("opencode").join("opencode.json");
        assert_eq!(
            opencode::read_configured(&config).unwrap().as_deref(),
            Some(NEW)
        );
        assert_eq!(tokens.client("claude-code"), Some(claude_token));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn clients_the_app_did_not_connect_are_left_alone() {
        let folder = scratch("foreign");
        let (connections, fake, tokens) = setup(&folder);
        *fake.entry.lock().unwrap() = Some((OLD.into(), "theirs".into()));
        assert!(connections.rewrite_urls(NEW, &tokens).is_empty());
        assert_eq!(
            fake.entry.lock().unwrap().clone(),
            Some((OLD.into(), "theirs".into()))
        );
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_failed_connect_keeps_the_old_token_and_says_why() {
        let folder = scratch("failed");
        let (connections, _fake, tokens) = setup(&folder);
        connections
            .connect(ClientKind::OpenCode, OLD, &tokens)
            .unwrap();
        let before = tokens.client("opencode").unwrap();
        std::fs::write(folder.join("opencode").join("opencode.json"), "{ broken").unwrap();
        let error = connections
            .connect(ClientKind::OpenCode, NEW, &tokens)
            .unwrap_err();
        assert!(error.contains("left as it is"), "{error}");
        assert_eq!(tokens.client("opencode"), Some(before));
        assert_eq!(
            connections
                .view(ClientKind::OpenCode, Some(NEW))
                .last_error
                .as_deref(),
            Some(error.as_str())
        );
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn client_names_are_checked() {
        assert_eq!(parse_client("claudeCode"), Ok(ClientKind::ClaudeCode));
        assert_eq!(parse_client("openCode"), Ok(ClientKind::OpenCode));
        assert!(parse_client("codex").is_err());
        assert!(parse_client("").is_err());
    }
}
