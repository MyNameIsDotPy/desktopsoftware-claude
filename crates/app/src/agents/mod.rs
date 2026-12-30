// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The agents engine wired into the app (task T1.10, `docs/agents/`).
//!
//! [`AgentsState`] is managed in `setup` and holds [`Agents`]:
//!
//! - the [`AgentStore`] at `<data>/agents.sqlite3`;
//! - the [`Engine`] with the engine, file, system and project tools;
//! - the [`AppPolicy`] built from `settings.agents.roots` (the defaults
//!   Downloads, Desktop and Documents are stored on first start), with the
//!   app's data and log folders always denied;
//! - the MCP server ([`ServerControl`]) and its tokens ([`AgentTokens`]);
//! - an upkeep thread: pending plans expire every 10 minutes, history older
//!   than 30 days is purged daily.
//!
//! At start, plans a crash left executing become failed and runs left
//! running are marked failed. The MCP server starts on Tauri's async
//! runtime when `agents.enabled`; a failure is logged and shown in
//! `agents_status`, never stopping the app. On exit the server and the
//! upkeep thread stop.
//!
//! If the store or the policy can't be opened, the app still starts and
//! every `agents_*` command answers with the reason.
//!
//! The user's decisions (approve, deny, undo) run with the policy in force
//! at that moment ([`AppPolicy::current`]), not the one the engine was
//! built with, so a folder removed in Settings is not used by an approval
//! made afterwards.

pub mod acl;
pub mod audit;
pub mod connect;
pub mod elevated;
pub mod events;
pub mod ipc;
pub mod mcp;
pub mod policy;
pub mod tokens;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use core_agents::approval::WaitMode;
use core_agents::engine::{
    ApproveOutcome, AuditSink, Clock, Engine, EngineEvents, EngineParts, USER_ACTOR, system_clock,
};
use core_agents::exec::ElevatedRunner;
use core_agents::journal::{History, UndoReport};
use core_agents::mcp::TokenAuth;
use core_agents::store::{PlanList, PlanRecord, RunState};
use core_agents::tools::system::change::PowerPin;
use core_agents::{
    AgentStore, PathPolicy, PlanId, PolicySource, Root, RunId, RunnerKind, SkippedRoot, ToolError,
    ToolRegistry,
};
use tauri::{AppHandle, Manager};

use crate::settings::{AGENTS_DEFAULT_WAIT_MINUTES, AgentRoot, AgentSettings, SettingsStore};
use audit::AppAudit;
use events::{AppEvents, Emit};
use mcp::{ServerControl, ServerStatus};
use policy::{AppPolicy, Loaded};
use tokens::AgentTokens;

/// The agents database in the data folder.
pub const STORE_FILE: &str = "agents.sqlite3";

/// How often pending plans are checked for expiry.
const EXPIRE_EVERY: Duration = Duration::from_secs(10 * 60);
/// How often old history is purged, in milliseconds.
const PURGE_EVERY_MS: i64 = 24 * 60 * 60 * 1000;
/// How long the exit waits for the MCP server to stop.
const STOP_WAIT: Duration = Duration::from_secs(3);
/// How many runs are looked at when marking unfinished ones failed.
const RUN_SCAN: usize = 10_000;

/// The upkeep thread and the way to stop it.
struct Upkeep {
    stop: mpsc::Sender<()>,
    thread: std::thread::JoinHandle<()>,
}

/// Everything [`Agents`] is built from; tests fill it with stand-ins.
pub struct Parts {
    pub store: Arc<AgentStore>,
    pub registry: ToolRegistry,
    pub policy: AppPolicy,
    pub events: Arc<dyn EngineEvents>,
    pub emit: Arc<dyn Emit>,
    pub audit: Arc<dyn AuditSink>,
    /// Runs the administrator steps (the elevated helper in the app).
    pub elevated: Arc<dyn ElevatedRunner>,
    pub tokens: AgentTokens,
    pub token_path: PathBuf,
    pub token_error: Option<String>,
    pub clock: Clock,
}

/// The agents engine and everything around it.
pub struct Agents {
    store: Arc<AgentStore>,
    engine: Arc<Engine>,
    policy: Arc<AppPolicy>,
    tokens: Arc<AgentTokens>,
    token_path: PathBuf,
    token_error: Option<String>,
    server: ServerControl,
    emit: Arc<dyn Emit>,
    clock: Clock,
    upkeep: Mutex<Option<Upkeep>>,
    /// Claude Code and OpenCode connections (T1.12).
    connections: Arc<connect::Connections>,
}

impl std::fmt::Debug for Agents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Agents")
            .field("server", &self.server)
            .finish_non_exhaustive()
    }
}

/// The tools agents get: engine, files, system, projects
/// ([`core_agents::default_registry`]). The app's engine and the elevated
/// helper ([`elevated`]) both build their registry here, with the app's
/// data folder `data` (`crate::data_dir`, or `settings::saved_data_dir` in
/// the helper: the same folder), where the system change tools find the
/// quarantine and the debloat and service backups the pages use.
/// `power_pin` reads the power plan pinned on the Power page (the app
/// passes it; the helper, which never runs power plan steps, has none).
/// With the `agent-test-helper` feature the test step `test.admin_echo` is
/// added.
pub fn registry(
    store: Arc<AgentStore>,
    data: &Path,
    power_pin: Option<PowerPin>,
) -> Result<ToolRegistry, String> {
    let failed = |error: core_agents::RegistryError| {
        format!("The agent tools could not be set up: {error}.")
    };
    let mut system_env = core_agents::tools::system::SystemChangeEnv::new(data);
    if let Some(pin) = power_pin {
        system_env = system_env.with_power_pin(pin);
    }
    #[cfg_attr(not(feature = "agent-test-helper"), allow(unused_mut))]
    let mut registry = core_agents::default_registry(store, system_env).map_err(failed)?;
    #[cfg(feature = "agent-test-helper")]
    core_agents::elevated::test_kind::register(&mut registry).map_err(failed)?;
    Ok(registry)
}

/// The folders the agents' policy always denies besides the standard list:
/// the app's data folder and its log folder. The elevated helper uses the
/// same list, so nothing here creates a folder (the app creates its log
/// folder at its own start).
pub fn extra_denied(data: &Path) -> Vec<PathBuf> {
    vec![data.to_path_buf(), crate::logging::log_directory_path()]
}

/// The app's main window as a raw `HWND`, the owner of the elevated
/// helper's UAC prompt (asked each time, as the window may be re-created).
#[cfg(windows)]
fn main_window(app: &AppHandle) -> core_agents::elevated::OwnerWindow {
    let app = app.clone();
    Arc::new(move || {
        app.get_webview_window("main")
            .and_then(|window| window.hwnd().ok())
            .map(|hwnd| hwnd.0 as isize)
    })
}

/// The elevated helper runner of the app (ADR-007).
#[cfg(windows)]
fn elevated_runner(app: &AppHandle, registry: Arc<ToolRegistry>) -> Arc<dyn ElevatedRunner> {
    Arc::new(core_agents::elevated::PipeElevatedRunner::with_owner(
        registry,
        Some(main_window(app)),
    ))
}

#[cfg(not(windows))]
fn elevated_runner(_app: &AppHandle, _registry: Arc<ToolRegistry>) -> Arc<dyn ElevatedRunner> {
    Arc::new(core_agents::exec::NoElevation)
}

/// Marks runs left running by a crash (or a closed app) as failed.
fn fail_unfinished_runs(store: &AgentStore, now_ms: i64) -> usize {
    let runs = match store.list_runs(RUN_SCAN) {
        Ok(runs) => runs,
        Err(error) => {
            tracing::warn!(%error, "unfinished agent runs could not be listed");
            return 0;
        }
    };
    runs.into_iter()
        .filter(|run| run.state == RunState::Running)
        .filter(|run| {
            store
                .set_run_state(&run.id, RunState::Failed, now_ms)
                .is_ok()
        })
        .count()
}

/// One round of upkeep: expire due plans, and purge when a day has passed.
fn upkeep_once(engine: &Engine, store: &AgentStore, now_ms: i64, last_purge: &mut Option<i64>) {
    match engine.expire_due() {
        Ok(expired) if !expired.is_empty() => {
            tracing::info!(count = expired.len(), "agent plans expired")
        }
        Ok(_) => {}
        Err(error) => tracing::warn!(%error, "agent plans could not be expired"),
    }
    if last_purge.is_none_or(|last| now_ms.saturating_sub(last) >= PURGE_EVERY_MS) {
        match store.purge(now_ms) {
            Ok(counts) => tracing::info!(?counts, "agent history purged"),
            Err(error) => tracing::warn!(%error, "agent history could not be purged"),
        }
        *last_purge = Some(now_ms);
    }
}

impl Agents {
    /// Builds the engine from `parts`, recovers what a crash left behind
    /// and starts the upkeep thread. The server is started separately
    /// ([`Agents::apply_server_setting`]).
    pub fn from_parts(parts: Parts) -> Self {
        let policy = Arc::new(parts.policy);
        let mut engine_parts = EngineParts::new(
            Arc::new(parts.registry),
            parts.store.clone(),
            policy.current(),
        );
        // Approvals, executions and undos use the policy in force at that
        // moment, not this first one.
        engine_parts.policy = policy.clone();
        engine_parts.events = parts.events;
        engine_parts.audit = parts.audit;
        engine_parts.elevated = parts.elevated;
        engine_parts.clock = parts.clock.clone();
        let engine = Arc::new(Engine::new(engine_parts));
        match engine.recover_interrupted() {
            Ok(recovered) if !recovered.is_empty() => {
                tracing::warn!(
                    count = recovered.len(),
                    "agent plans interrupted by the last exit marked failed"
                )
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(%error, "interrupted agent plans could not be recovered"),
        }
        let failed = fail_unfinished_runs(&parts.store, (parts.clock)());
        if failed > 0 {
            tracing::warn!(count = failed, "agent runs left running marked failed");
        }
        // Client tokens live next to the external token.
        let connections = Arc::new(connect::Connections::live(
            parts.token_path.with_file_name(tokens::CLIENTS_FILE),
        ));
        connections.load_tokens(&parts.tokens);
        let agents = Self {
            store: parts.store,
            engine,
            policy,
            connections,
            tokens: Arc::new(parts.tokens),
            token_path: parts.token_path,
            token_error: parts.token_error,
            server: ServerControl::default(),
            emit: parts.emit,
            clock: parts.clock,
            upkeep: Mutex::new(None),
        };
        agents.start_upkeep();
        agents
    }

    /// Opens everything for the app with data folder `data`.
    pub fn open(app: &AppHandle, data: &Path) -> Result<Self, String> {
        let store =
            Arc::new(AgentStore::open(&data.join(STORE_FILE)).map_err(|error| error.to_string())?);
        let settings = app.state::<SettingsStore>();
        let saved = settings.get().agents.roots;
        let extra_denied = extra_denied(data);
        let (policy, loaded) = AppPolicy::load(saved.as_deref(), extra_denied)?;
        if loaded == Loaded::Defaults {
            let roots = policy::to_settings(policy.current().roots());
            // Nothing found (yet): try again at the next start rather than
            // storing an empty list, which means "the user removed all".
            if !roots.is_empty()
                && let Err(error) = settings.set_agent_roots(roots)
            {
                tracing::warn!(%error, "the default agent folders could not be saved");
            }
        }
        let token_path = data.join(tokens::TOKEN_FILE);
        let (external, token_error) = match tokens::load_or_create(&token_path) {
            Ok(token) => (Some(token), None),
            Err(error) => {
                tracing::warn!(%error, "no MCP token");
                (None, Some(error))
            }
        };
        let wait_app = app.clone();
        let wait: tokens::WaitSetting = Arc::new(move || {
            let minutes = wait_app
                .try_state::<SettingsStore>()
                .map_or(AGENTS_DEFAULT_WAIT_MINUTES, |store| {
                    store.get().agents.approval_wait_minutes
                });
            Duration::from_secs(60 * u64::from(minutes))
        });
        // The Power page's pin, read the way its watchdog reads it.
        let pin_app = app.clone();
        let power_pin: PowerPin = Arc::new(move || {
            pin_app
                .try_state::<crate::ipc::system::PowerPlanState>()
                .and_then(|state| state.pinned())
        });
        let registry = registry(store.clone(), data, Some(power_pin))?;
        // The helper's runner checks plans against the same tools before
        // the UAC prompt.
        let elevated = elevated_runner(app, Arc::new(registry.clone()));
        Ok(Self::from_parts(Parts {
            registry,
            elevated,
            store,
            policy,
            events: Arc::new(AppEvents(app.clone())),
            emit: Arc::new(app.clone()),
            audit: Arc::new(AppAudit(app.clone())),
            tokens: AgentTokens::new(external, wait),
            token_path,
            token_error,
            clock: system_clock(),
        }))
    }

    fn start_upkeep(&self) {
        let (stop, wake) = mpsc::channel::<()>();
        let engine = self.engine.clone();
        let store = self.store.clone();
        let clock = self.clock.clone();
        let spawned = std::thread::Builder::new()
            .name("agents-upkeep".into())
            .spawn(move || {
                let mut last_purge = None;
                loop {
                    upkeep_once(&engine, &store, clock(), &mut last_purge);
                    match wake.recv_timeout(EXPIRE_EVERY) {
                        Err(RecvTimeoutError::Timeout) => continue,
                        Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            });
        match spawned {
            Ok(thread) => {
                *self.upkeep.lock().unwrap_or_else(|p| p.into_inner()) =
                    Some(Upkeep { stop, thread })
            }
            Err(error) => tracing::warn!(%error, "the agents upkeep thread could not start"),
        }
    }

    fn stop_upkeep(&self) {
        let upkeep = self.upkeep.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Some(upkeep) = upkeep {
            let _ = upkeep.stop.send(());
            let _ = upkeep.thread.join();
        }
    }

    /// Stops the upkeep thread of a test fixture.
    #[cfg(test)]
    fn shutdown_upkeep_for_tests(&self) {
        self.stop_upkeep();
    }

    /// The engine.
    pub fn engine(&self) -> &Arc<Engine> {
        &self.engine
    }

    /// The policy in force.
    pub fn policy(&self) -> &Arc<AppPolicy> {
        &self.policy
    }

    /// The Claude Code and OpenCode connections.
    pub fn connections(&self) -> &Arc<connect::Connections> {
        &self.connections
    }

    /// The tokens.
    pub fn tokens(&self) -> &Arc<AgentTokens> {
        &self.tokens
    }

    /// Where the MCP server is.
    pub fn server_status(&self) -> ServerStatus {
        self.server.status()
    }

    fn record(&self, plan_id: &PlanId) -> Result<PlanRecord, ToolError> {
        self.store
            .get_plan(plan_id)?
            .ok_or_else(|| ToolError::NotFound(format!("The plan {plan_id}")))
    }

    /// One plan.
    pub fn plan(&self, plan_id: &PlanId) -> Result<PlanRecord, ToolError> {
        self.record(plan_id)
    }

    /// The plans waiting for the user.
    pub fn pending(&self) -> Result<PlanList, ToolError> {
        self.engine.pending()
    }

    /// The newest `limit` plans.
    pub fn history(&self, limit: usize) -> Result<History, ToolError> {
        self.engine.history(limit)
    }

    /// The user allows `plan_id`, shown with `hash`. A waiting tool call
    /// runs it; otherwise it runs here, with the policy in force now (the
    /// engine asks [`AppPolicy`]). Call from a blocking thread.
    pub fn approve(&self, plan_id: &PlanId, hash: &str) -> Result<ApproveOutcome, ToolError> {
        self.engine.approve(plan_id, hash, USER_ACTOR)
    }

    /// The user refuses `plan_id`.
    pub fn deny(&self, plan_id: &PlanId, reason: Option<&str>) -> Result<PlanRecord, ToolError> {
        self.engine.deny(plan_id, USER_ACTOR, reason)
    }

    /// The user undoes every undoable step of `plan_id`.
    pub fn undo_plan(&self, plan_id: &PlanId) -> Result<UndoReport, ToolError> {
        self.engine.undo_plan(plan_id, USER_ACTOR)
    }

    /// The user undoes step `index` of `plan_id`.
    pub fn undo_step(&self, plan_id: &PlanId, index: u32) -> Result<UndoReport, ToolError> {
        self.engine.undo_step(plan_id, index, USER_ACTOR)
    }

    /// Checks `roots` through a new policy, stores the ones it accepts
    /// (normalised) and puts the policy in force. Returns the stored roots
    /// and the refused ones with reasons. Call from a blocking thread.
    pub fn set_roots(
        &self,
        roots: Vec<Root>,
        settings: &SettingsStore,
    ) -> Result<(Vec<AgentRoot>, Vec<SkippedRoot>), String> {
        let (next, skipped) = self.policy.build(roots)?;
        let accepted = policy::to_settings(next.roots());
        settings
            .set_agent_roots(accepted.clone())
            .map_err(|error| format!("The folders could not be saved: {error}."))?;
        self.policy.replace(next, skipped.clone());
        Ok((accepted, skipped))
    }

    /// Makes a new external token; the old one stops working at once.
    pub fn rotate_token(&self) -> Result<(), String> {
        let token = tokens::new_token()?;
        tokens::write_token(&self.token_path, &token)?;
        self.tokens.replace_external(token);
        tracing::info!("MCP token rotated");
        Ok(())
    }

    /// The external token (the secret) and the server's URL.
    pub fn connection(&self) -> Result<(Option<String>, String), String> {
        let token = self.tokens.external().ok_or_else(|| {
            self.token_error
                .clone()
                .unwrap_or_else(|| "There is no MCP token.".into())
        })?;
        Ok((self.server.status().url, token))
    }

    /// Starts, restarts or stops the MCP server as `settings` say, and
    /// announces the result (`agents://server`).
    pub async fn apply_server_setting(&self, settings: &AgentSettings) -> ServerStatus {
        let status = if !settings.enabled {
            self.server.stop(false).await
        } else if !self.tokens.has_external() {
            self.server.stop(true).await;
            let why = self
                .token_error
                .clone()
                .unwrap_or_else(|| "There is no MCP token.".into());
            self.server
                .refuse(true, format!("The MCP server was not started: {why}"))
        } else {
            let auth: Arc<dyn TokenAuth> = self.tokens.clone();
            let policy: Arc<dyn PolicySource> = self.policy.clone();
            let status = self
                .server
                .start(settings.mcp_port, self.engine.clone(), auth, policy)
                .await;
            // The port may differ from the one clients were connected to
            // (it was taken): move them to the server's address.
            if let Some(url) = status.url.clone() {
                let connections = self.connections.clone();
                let tokens = self.tokens.clone();
                let _ = tauri::async_runtime::spawn_blocking(move || {
                    connections.rewrite_urls(&url, &tokens)
                })
                .await;
            }
            status
        };
        events::send(self.emit.as_ref(), events::SERVER, &status);
        status
    }

    /// Stops the server (waiting at most a few seconds) and the upkeep.
    pub fn shutdown(self: &Arc<Self>) {
        let (done, wait) = mpsc::channel();
        let agents = self.clone();
        tauri::async_runtime::spawn(async move {
            agents.server.stop(false).await;
            let _ = done.send(());
        });
        if wait.recv_timeout(STOP_WAIT).is_err() {
            tracing::warn!("the MCP server did not stop in time");
        }
        self.stop_upkeep();
    }

    /// A token for a run the app starts (task T2.2).
    pub fn issue_run_token(
        &self,
        run_id: RunId,
        runner: RunnerKind,
        mode: WaitMode,
    ) -> Result<String, String> {
        self.tokens.issue_run_token(run_id, runner, mode)
    }

    /// The policy in force (for runs the app starts).
    pub fn current_policy(&self) -> Arc<PathPolicy> {
        self.policy.current()
    }
}

/// The agents, as managed state: available, or the reason they are not.
pub struct AgentsState(Result<Arc<Agents>, String>);

impl AgentsState {
    /// Opens the agents for the app and starts the MCP server in the
    /// background if enabled. Never fails: a problem is kept and reported
    /// by every `agents_*` command.
    pub fn start(app: &AppHandle, data: &Path) -> Self {
        match Agents::open(app, data) {
            Ok(agents) => {
                let agents = Arc::new(agents);
                let starting = agents.clone();
                let app = app.clone();
                tauri::async_runtime::spawn(async move {
                    let settings = app.state::<SettingsStore>().get().agents;
                    starting.apply_server_setting(&settings).await;
                });
                Self(Ok(agents))
            }
            Err(error) => {
                tracing::warn!(%error, "the agents engine is not available");
                Self(Err(error))
            }
        }
    }

    /// The agents, or why they are not available.
    pub fn get(&self) -> Result<Arc<Agents>, String> {
        self.0
            .as_ref()
            .cloned()
            .map_err(|error| format!("Agents are not available: {error}"))
    }

    /// Why the agents are not available, if they are not.
    pub fn error(&self) -> Option<&str> {
        self.0.as_ref().err().map(String::as_str)
    }

    /// Stops the MCP server and the upkeep thread (on exit).
    pub fn shutdown(&self) {
        if let Ok(agents) = &self.0 {
            agents.shutdown();
        }
    }
}

#[cfg(test)]
mod tests;
