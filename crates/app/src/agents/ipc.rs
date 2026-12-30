// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! `agents_*` commands for the frontend (spec: `docs/agents/ipc.md`).
//!
//! Every argument is checked here first by a pure function (tested below):
//! plan ids with [`PlanId::parse`], hashes as 64 lower-case hex
//! characters, folders as absolute local paths, limits and lengths within
//! bounds. Errors are readable sentences. Work that touches the database
//! or the disk runs on a blocking thread.
//!
//! These commands are the only way to approve, deny or undo a plan; the MCP
//! server has no such path. They are reachable only from the app's own
//! window.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use core_agents::engine::ApproveOutcome;
use core_agents::exec::{ExecutionReport, StepStatus};
use core_agents::journal::{History, UndoReport};
use core_agents::store::{PlanList, PlanRecord, PlanState};
use core_agents::{
    CommandView, PlanId, Risk, Root, SkippedRoot, Source, Tier, ToolRegistry, Undoable,
};
use serde::Serialize;
use tauri::State;

use super::mcp::ServerStatus;
use super::{Agents, AgentsState};
use crate::settings::{AgentRoot, SettingsStore};

/// The most folders agents may be given.
pub const MAX_ROOTS: usize = 64;
/// The longest folder path accepted, in characters.
pub const MAX_PATH_CHARS: usize = 1024;
/// The longest reason for a denial, in characters.
pub const MAX_REASON_CHARS: usize = 500;
/// The most history entries one call returns.
pub const MAX_HISTORY: u32 = 500;
/// History entries returned when no limit is given.
pub const DEFAULT_HISTORY: u32 = 50;
/// The highest step index accepted (plans have at most 5000 steps).
pub const MAX_STEP_INDEX: u32 = 4999;

// ---- argument checks -------------------------------------------------------

/// A plan id from the frontend.
pub fn parse_plan_id(raw: &str) -> Result<PlanId, String> {
    PlanId::parse(raw).map_err(|_| "That is not the id of a plan.".to_string())
}

/// A plan hash from the frontend: 64 lower-case hex characters.
pub fn check_hash(raw: &str) -> Result<(), String> {
    if raw.len() == 64 && raw.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        Ok(())
    } else {
        Err("That is not the hash of a plan; open the plan again and allow it from there.".into())
    }
}

/// An optional denial reason: trimmed, empty means none, at most
/// [`MAX_REASON_CHARS`] characters, no control characters.
pub fn check_reason(raw: Option<String>) -> Result<Option<String>, String> {
    let Some(reason) = raw else { return Ok(None) };
    let reason = reason.trim();
    if reason.is_empty() {
        return Ok(None);
    }
    if reason.chars().count() > MAX_REASON_CHARS {
        return Err(format!(
            "The reason is too long; use at most {MAX_REASON_CHARS} characters."
        ));
    }
    if reason.chars().any(char::is_control) {
        return Err("The reason may not contain line breaks or control characters.".into());
    }
    Ok(Some(reason.to_string()))
}

/// A history limit: 1 to [`MAX_HISTORY`], [`DEFAULT_HISTORY`] if none.
pub fn check_limit(raw: Option<u32>) -> Result<usize, String> {
    match raw.unwrap_or(DEFAULT_HISTORY) {
        0 => Err("Ask for at least one history entry.".into()),
        n if n > MAX_HISTORY => Err(format!(
            "Ask for at most {MAX_HISTORY} history entries at a time."
        )),
        n => Ok(n as usize),
    }
}

/// A step index: 0 to [`MAX_STEP_INDEX`].
pub fn check_step_index(index: u32) -> Result<u32, String> {
    if index > MAX_STEP_INDEX {
        Err("That is not a step of the plan.".into())
    } else {
        Ok(index)
    }
}

/// Whether `path` is an absolute local drive path (`C:\...`).
fn is_absolute_drive_path(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    let mut components = path.components();
    let drive = matches!(
        components.next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_))
    );
    drive && matches!(components.next(), Some(Component::RootDir))
}

/// The folders from the frontend: at most [`MAX_ROOTS`], each an absolute
/// local path of at most [`MAX_PATH_CHARS`] characters. Everything else
/// (links, system folders, overlaps, secrets...) is checked by the path
/// policy.
pub fn parse_roots(raw: Vec<AgentRoot>) -> Result<Vec<Root>, String> {
    if raw.len() > MAX_ROOTS {
        return Err(format!("Agents may be given at most {MAX_ROOTS} folders."));
    }
    raw.into_iter()
        .map(|root| {
            let text = root.path.trim();
            if text.is_empty() {
                return Err("A folder path is empty.".to_string());
            }
            if text.chars().count() > MAX_PATH_CHARS {
                return Err("A folder path is too long.".to_string());
            }
            if text.chars().any(char::is_control) {
                return Err("A folder path contains control characters.".to_string());
            }
            let path = PathBuf::from(text);
            if !is_absolute_drive_path(&path) {
                return Err(format!(
                    "{text} is not a full folder path such as C:\\Users\\you\\Downloads."
                ));
            }
            Ok(Root {
                path,
                access: root.access,
            })
        })
        .collect()
}

// ---- views -----------------------------------------------------------------

/// One step of a plan, for the UI.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StepView {
    pub index: u32,
    /// The step kind (`files.move`, ...).
    pub kind: String,
    /// What it does, as one sentence.
    pub describe: String,
    pub risk: Risk,
    pub undoable: bool,
    /// `notRun`, `running`, `unsure`, `done`, `failed` or `undone`.
    pub status: StepStatus,
    /// Why it failed.
    pub error: Option<String>,
    /// For a step that runs a command: the exact text that runs and its
    /// folder, from the step's handler (`StepHandler::command_text`).
    pub command: Option<CommandView>,
}

/// A plan, for the UI.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanView {
    pub plan_id: PlanId,
    /// The tool that made it.
    pub tool: String,
    /// The tool's tier, from its spec: `read`, `change` or `command`. A
    /// tool the app no longer has counts as `command` (fail safe: the
    /// dialog then asks for the command confirmation).
    pub tier: Tier,
    /// Whether an agent's call is blocked waiting for this answer right now
    /// (false for queued and background plans).
    pub interactive: bool,
    pub summary: String,
    /// Who asked for it.
    pub source: Source,
    /// The audit actor of `source`.
    pub actor: String,
    pub state: PlanState,
    pub steps: Vec<StepView>,
    pub needs_admin: bool,
    /// The highest step risk.
    pub risk: Risk,
    pub undoable: Undoable,
    pub created_ms: i64,
    pub expires_ms: i64,
    pub decided_ms: Option<i64>,
    pub decided_by: Option<String>,
    /// Why it failed.
    pub error: Option<String>,
    /// What the user approves with `agents_approve`.
    pub hash: String,
}

impl PlanView {
    /// The view of `record`, with each step's status from the journal, the
    /// tier and command texts from `registry`, and `interactive` from the
    /// approval queue.
    pub fn of(
        record: &PlanRecord,
        statuses: &[core_agents::exec::StepReport],
        registry: &ToolRegistry,
        interactive: bool,
    ) -> Self {
        let plan = &record.plan;
        let tier = registry
            .find(&plan.tool)
            .map_or(Tier::Command, |tool| tool.spec().tier);
        let steps = plan
            .steps
            .iter()
            .map(|step| {
                let report = statuses.iter().find(|r| r.index == step.index);
                StepView {
                    index: step.index,
                    kind: step.kind.clone(),
                    describe: step.describe.clone(),
                    risk: step.risk,
                    undoable: step.undoable,
                    status: report.map_or(StepStatus::NotRun, |r| r.status),
                    error: report.and_then(|r| r.error.clone()),
                    command: registry
                        .step_handler(&step.kind)
                        .and_then(|handler| handler.command_text(step)),
                }
            })
            .collect();
        Self {
            plan_id: plan.id.clone(),
            tool: plan.tool.clone(),
            tier,
            interactive,
            summary: plan.summary.clone(),
            source: plan.source.clone(),
            actor: plan.source.actor(),
            state: record.state,
            steps,
            needs_admin: plan.needs_admin,
            risk: plan.risk(),
            undoable: plan.undoable,
            created_ms: plan.created_ms,
            expires_ms: plan.expires_ms,
            decided_ms: record.decided_ms,
            decided_by: record.decided_by.clone(),
            error: record.error.clone(),
            hash: plan.hash.clone(),
        }
    }
}

/// `agents_pending`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingView {
    /// Oldest first.
    pub plans: Vec<PlanView>,
    /// Plans changed outside the app; they can never be approved.
    pub tampered: usize,
    /// Rows that could not be read at all.
    pub unreadable: usize,
}

/// `agents_history`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryView {
    /// Newest first.
    pub plans: Vec<PlanView>,
    pub tampered: usize,
    pub unreadable: usize,
}

/// `agents_approve`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ApproveView {
    /// The agent's waiting call runs the plan; follow it through the
    /// `agents://step` and `agents://plan-finished` events.
    HandedToAgent { plan_id: PlanId },
    /// Nobody was waiting, so it ran now.
    Executed { report: ExecutionReport },
}

impl From<ApproveOutcome> for ApproveView {
    fn from(outcome: ApproveOutcome) -> Self {
        match outcome {
            ApproveOutcome::HandedToWaiter(record) => Self::HandedToAgent {
                plan_id: record.plan.id,
            },
            ApproveOutcome::Executed(report) => Self::Executed { report },
        }
    }
}

/// `agents_roots_set`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RootsView {
    /// The folders now in force, as stored.
    pub roots: Vec<AgentRoot>,
    /// The folders refused, with reasons.
    pub skipped: Vec<SkippedRoot>,
}

/// `agents_status`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusView {
    /// Whether the engine could be opened.
    pub available: bool,
    /// Why not.
    pub error: Option<String>,
    /// `agents.enabled`.
    pub enabled: bool,
    pub server: ServerStatus,
    /// The MCP URL while the server runs.
    pub url: Option<String>,
    /// The folders in force.
    pub roots: Vec<AgentRoot>,
    /// Stored folders that could not be used, with reasons.
    pub skipped_roots: Vec<SkippedRoot>,
    /// How many plans wait for the user.
    pub pending_count: usize,
}

/// `agents_connection_info`: **contains the secret token**.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionInfo {
    /// The MCP URL, `null` while the server is not running.
    pub url: Option<String>,
    /// The bearer token for `Authorization: Bearer <token>`.
    pub token: String,
}

fn plan_views(agents: &Agents, records: &[PlanRecord]) -> Result<Vec<PlanView>, String> {
    records
        .iter()
        .map(|record| {
            let statuses = agents
                .engine()
                .executor()
                .step_reports(record)
                .map_err(|e| e.to_string())?;
            Ok(view_of(agents, record, &statuses))
        })
        .collect()
}

fn pending_view(agents: &Agents, list: PlanList) -> Result<PendingView, String> {
    Ok(PendingView {
        plans: plan_views(agents, &list.plans)?,
        tampered: list.tampered.len(),
        unreadable: list.unreadable,
    })
}

/// [`PlanView::of`] with the engine's registry and approval queue.
pub(crate) fn view_of(
    agents: &Agents,
    record: &PlanRecord,
    statuses: &[core_agents::exec::StepReport],
) -> PlanView {
    let engine = agents.engine();
    PlanView::of(
        record,
        statuses,
        engine.registry(),
        engine.queue().is_interactive(&record.plan.id),
    )
}

fn history_view(agents: &Agents, history: History) -> HistoryView {
    HistoryView {
        plans: history
            .entries
            .iter()
            .map(|entry| view_of(agents, &entry.record, &entry.steps))
            .collect(),
        tampered: history.tampered.len(),
        unreadable: history.unreadable,
    }
}

fn plan_view(agents: &Agents, plan_id: &PlanId) -> Result<PlanView, String> {
    let record = agents.plan(plan_id).map_err(|e| e.to_string())?;
    Ok(plan_views(agents, std::slice::from_ref(&record))?.remove(0))
}

// ---- commands --------------------------------------------------------------

/// Runs `work` with the agents on a blocking thread.
async fn with_agents<T, F>(state: State<'_, AgentsState>, work: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(Arc<Agents>) -> Result<T, String> + Send + 'static,
{
    let agents = state.get()?;
    crate::jobs::blocking(move || work(agents)).await
}

/// Whether agents work, the server, the folders and the pending count.
#[tauri::command]
pub async fn agents_status(
    state: State<'_, AgentsState>,
    settings: State<'_, SettingsStore>,
) -> Result<StatusView, String> {
    let saved = settings.get().agents;
    let agents = match state.get() {
        Ok(agents) => agents,
        Err(_) => {
            return Ok(StatusView {
                available: false,
                error: state.error().map(str::to_string),
                enabled: saved.enabled,
                server: ServerStatus {
                    enabled: saved.enabled,
                    ..ServerStatus::default()
                },
                url: None,
                roots: Vec::new(),
                skipped_roots: Vec::new(),
                pending_count: 0,
            });
        }
    };
    crate::jobs::blocking(move || {
        let pending = agents.pending().map_err(|e| e.to_string())?;
        let server = agents.server_status();
        Ok(StatusView {
            available: true,
            error: None,
            enabled: saved.enabled,
            url: server.url.clone(),
            server,
            roots: super::policy::to_settings(agents.policy().current().roots()),
            skipped_roots: agents.policy().skipped(),
            pending_count: pending.plans.len(),
        })
    })
    .await
}

/// The plans waiting for the user, oldest first.
#[tauri::command]
pub async fn agents_pending(state: State<'_, AgentsState>) -> Result<PendingView, String> {
    with_agents(state, |agents| {
        let list = agents.pending().map_err(|e| e.to_string())?;
        pending_view(&agents, list)
    })
    .await
}

/// One plan.
#[tauri::command]
pub async fn agents_plan(
    state: State<'_, AgentsState>,
    plan_id: String,
) -> Result<PlanView, String> {
    let plan_id = parse_plan_id(&plan_id)?;
    with_agents(state, move |agents| plan_view(&agents, &plan_id)).await
}

/// The user allows a plan they were shown with `hash`.
#[tauri::command]
pub async fn agents_approve(
    state: State<'_, AgentsState>,
    plan_id: String,
    hash: String,
) -> Result<ApproveView, String> {
    let plan_id = parse_plan_id(&plan_id)?;
    check_hash(&hash)?;
    with_agents(state, move |agents| {
        agents
            .approve(&plan_id, &hash)
            .map(ApproveView::from)
            .map_err(|e| e.to_string())
    })
    .await
}

/// The user refuses a plan.
#[tauri::command]
pub async fn agents_deny(
    state: State<'_, AgentsState>,
    plan_id: String,
    reason: Option<String>,
) -> Result<PlanView, String> {
    let plan_id = parse_plan_id(&plan_id)?;
    let reason = check_reason(reason)?;
    with_agents(state, move |agents| {
        agents
            .deny(&plan_id, reason.as_deref())
            .map_err(|e| e.to_string())?;
        plan_view(&agents, &plan_id)
    })
    .await
}

/// The newest plans, newest first.
#[tauri::command]
pub async fn agents_history(
    state: State<'_, AgentsState>,
    limit: Option<u32>,
) -> Result<HistoryView, String> {
    let limit = check_limit(limit)?;
    with_agents(state, move |agents| {
        agents
            .history(limit)
            .map(|history| history_view(&agents, history))
            .map_err(|e| e.to_string())
    })
    .await
}

/// Undoes every undoable step of a plan, last first.
#[tauri::command]
pub async fn agents_undo_plan(
    state: State<'_, AgentsState>,
    plan_id: String,
) -> Result<UndoReport, String> {
    let plan_id = parse_plan_id(&plan_id)?;
    with_agents(state, move |agents| {
        agents.undo_plan(&plan_id).map_err(|e| e.to_string())
    })
    .await
}

/// Undoes one step of a plan.
#[tauri::command]
pub async fn agents_undo_step(
    state: State<'_, AgentsState>,
    plan_id: String,
    index: u32,
) -> Result<UndoReport, String> {
    let plan_id = parse_plan_id(&plan_id)?;
    let index = check_step_index(index)?;
    with_agents(state, move |agents| {
        agents.undo_step(&plan_id, index).map_err(|e| e.to_string())
    })
    .await
}

/// Replaces the folders agents may use; each is checked by the path
/// policy, refused ones are returned with reasons and not stored.
#[tauri::command]
pub async fn agents_roots_set(
    app: tauri::AppHandle,
    state: State<'_, AgentsState>,
    roots: Vec<AgentRoot>,
) -> Result<RootsView, String> {
    let roots = parse_roots(roots)?;
    with_agents(state, move |agents| {
        use tauri::Manager;
        let settings = app.state::<SettingsStore>();
        let (roots, skipped) = agents.set_roots(roots, &settings)?;
        Ok(RootsView { roots, skipped })
    })
    .await
}

/// Makes a new MCP token; connected clients must be connected again.
/// Returns nothing: the token is read with `agents_connection_info`.
#[tauri::command]
pub async fn agents_token_rotate(state: State<'_, AgentsState>) -> Result<(), String> {
    with_agents(state, |agents| agents.rotate_token()).await
}

/// The MCP URL and **the secret token**, for the Connect page only.
#[tauri::command]
pub async fn agents_connection_info(
    state: State<'_, AgentsState>,
) -> Result<ConnectionInfo, String> {
    let agents = state.get()?;
    let (url, token) = agents.connection()?;
    Ok(ConnectionInfo { url, token })
}

/// Applies `agents.enabled` and `agents.mcpPort` as saved: (re)starts the
/// server, or stops it when disabled.
#[tauri::command]
pub async fn agents_server_restart(
    state: State<'_, AgentsState>,
    settings: State<'_, SettingsStore>,
) -> Result<ServerStatus, String> {
    let agents = state.get()?;
    let saved = settings.get().agents;
    Ok(agents.apply_server_setting(&saved).await)
}

#[cfg(test)]
mod tests {
    use core_agents::Access;

    use super::*;

    #[test]
    fn plan_ids_are_parsed() {
        let id = PlanId::new();
        assert_eq!(parse_plan_id(id.as_str()).unwrap(), id);
        assert!(parse_plan_id("").is_err());
        assert!(parse_plan_id("not-an-id").is_err());
        assert!(parse_plan_id(&id.as_str().to_uppercase()).is_err());
        assert_eq!(
            parse_plan_id("x").unwrap_err(),
            "That is not the id of a plan."
        );
    }

    #[test]
    fn hashes_are_64_lower_case_hex() {
        assert!(check_hash(&"a".repeat(64)).is_ok());
        assert!(check_hash(&"0123456789abcdef".repeat(4)).is_ok());
        assert!(check_hash(&"a".repeat(63)).is_err());
        assert!(check_hash(&"a".repeat(65)).is_err());
        assert!(check_hash(&"A".repeat(64)).is_err());
        assert!(check_hash(&"g".repeat(64)).is_err());
        assert!(check_hash("").is_err());
    }

    #[test]
    fn reasons_are_trimmed_and_bounded() {
        assert_eq!(check_reason(None), Ok(None));
        assert_eq!(check_reason(Some("   ".into())), Ok(None));
        assert_eq!(
            check_reason(Some("  not now ".into())),
            Ok(Some("not now".into()))
        );
        assert!(check_reason(Some("x".repeat(501))).is_err());
        assert!(check_reason(Some("x".repeat(500))).is_ok());
        assert!(check_reason(Some("a\nb".into())).is_err());
    }

    #[test]
    fn limits_and_indexes_are_bounded() {
        assert_eq!(check_limit(None), Ok(50));
        assert_eq!(check_limit(Some(1)), Ok(1));
        assert_eq!(check_limit(Some(500)), Ok(500));
        assert!(check_limit(Some(0)).is_err());
        assert!(check_limit(Some(501)).is_err());
        assert_eq!(check_step_index(0), Ok(0));
        assert_eq!(check_step_index(4999), Ok(4999));
        assert!(check_step_index(5000).is_err());
    }

    #[test]
    fn roots_must_be_absolute_local_paths() {
        let root = |path: &str| AgentRoot {
            path: path.into(),
            access: Access::Read,
        };
        let parsed = parse_roots(vec![root(r" D:\Work "), root(r"C:\Users\me\Downloads")]).unwrap();
        assert_eq!(parsed[0].path, PathBuf::from(r"D:\Work"));
        assert_eq!(parsed[0].access, Access::Read);
        for bad in [
            "",
            "  ",
            r"Work",
            r"\Work",
            r"D:Work",
            r"\\server\share",
            r"\\?\C:\Work",
            r"\\.\C:\Work",
            "C:\\a\u{7}b",
        ] {
            assert!(parse_roots(vec![root(bad)]).is_err(), "{bad:?}");
        }
        assert!(parse_roots(vec![root(&format!("C:\\{}", "a".repeat(1100)))]).is_err());
        assert!(parse_roots((0..65).map(|i| root(&format!("C:\\r{i}"))).collect()).is_err());
        assert!(parse_roots(Vec::new()).unwrap().is_empty());
    }

    #[test]
    fn root_access_has_its_wire_names() {
        let names: Vec<String> = [Access::Read, Access::ReadWrite]
            .iter()
            .map(|a| serde_json::to_string(a).unwrap())
            .collect();
        assert_eq!(names, ["\"read\"", "\"readWrite\""]);
        let bad: Result<AgentRoot, _> =
            serde_json::from_str(r#"{"path":"C:\\A","access":"write"}"#);
        assert!(bad.is_err());
    }
}
