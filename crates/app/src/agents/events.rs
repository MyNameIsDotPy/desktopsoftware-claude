// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The engine's events as Tauri events, and the "approval needed"
//! notification.
//!
//! | Event | Payload |
//! |---|---|
//! | `agents://plan-submitted` | [`PlanSubmitted`] |
//! | `agents://plan-decided` | [`PlanDecided`] |
//! | `agents://step` | [`StepEvent`] |
//! | `agents://plan-finished` | [`PlanFinished`] |
//! | `agents://undo-finished` | [`UndoFinished`] |
//! | `agents://server` | [`super::mcp::ServerStatus`] |
//!
//! Payloads are camelCase and carry ids, states and summaries only: never
//! file contents, arguments or tokens. The UI asks `agents_plan` for the
//! rest. When a plan arrives while the main window is hidden, minimised or
//! in the background, a Windows notification says so, if the user allows
//! notifications (`desktopNotifications`, as for jobs).

use core_agents::engine::EngineEvents;
use core_agents::store::PlanState;
use core_agents::{Plan, PlanId, Risk};
use serde::Serialize;
use tauri::{Emitter, Manager};
use tauri_plugin_notification::NotificationExt;

use crate::settings::SettingsStore;

/// A plan waits for the user.
pub const PLAN_SUBMITTED: &str = "agents://plan-submitted";
/// A pending plan was approved, denied or expired.
pub const PLAN_DECIDED: &str = "agents://plan-decided";
/// A step started or finished.
pub const STEP: &str = "agents://step";
/// A plan finished executing.
pub const PLAN_FINISHED: &str = "agents://plan-finished";
/// An undo of one step finished.
pub const UNDO_FINISHED: &str = "agents://undo-finished";
/// The MCP server started, stopped or failed.
pub const SERVER: &str = "agents://server";

/// The notification's title.
pub const NOTIFY_TITLE: &str = "Approval needed";

/// The longest summary put in a notification, in characters.
const NOTIFY_SUMMARY_CHARS: usize = 200;

/// Payload of [`PLAN_SUBMITTED`].
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanSubmitted {
    pub plan_id: PlanId,
    /// The tool that made it.
    pub tool: String,
    /// The plan's one-line summary.
    pub summary: String,
    /// Who asked (`mcp:<client>` or `agent:<runner>:<run>`).
    pub actor: String,
    pub step_count: usize,
    pub needs_admin: bool,
    pub risk: Risk,
    pub created_ms: i64,
    pub expires_ms: i64,
    /// An agent's call is blocked waiting for the answer (the dialog opens
    /// at once); false for queued and background plans (they wait in
    /// Pending).
    pub interactive: bool,
}

impl PlanSubmitted {
    /// The payload for `plan`.
    pub fn of(plan: &Plan, interactive: bool) -> Self {
        Self {
            interactive,
            plan_id: plan.id.clone(),
            tool: plan.tool.clone(),
            summary: plan.summary.clone(),
            actor: plan.source.actor(),
            step_count: plan.steps.len(),
            needs_admin: plan.needs_admin,
            risk: plan.risk(),
            created_ms: plan.created_ms,
            expires_ms: plan.expires_ms,
        }
    }
}

/// Payload of [`PLAN_DECIDED`].
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanDecided {
    pub plan_id: PlanId,
    /// `approved`, `denied` or `expired`.
    pub state: PlanState,
}

/// Whether a step event is its start or its end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum StepPhase {
    Started,
    Finished,
}

/// Payload of [`STEP`].
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StepEvent {
    pub plan_id: PlanId,
    /// The step's index, from 0.
    pub index: u32,
    pub phase: StepPhase,
    /// Why the step failed (finished only).
    pub error: Option<String>,
}

/// Payload of [`PLAN_FINISHED`].
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanFinished {
    pub plan_id: PlanId,
    /// `done` or `failed`.
    pub state: PlanState,
}

/// Payload of [`UNDO_FINISHED`].
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoFinished {
    pub plan_id: PlanId,
    pub index: u32,
    /// Why the undo was refused; `null` when it worked.
    pub error: Option<String>,
}

/// The notification text for a plan with `summary`, cut to a readable
/// length.
pub fn notify_body(summary: &str) -> String {
    let summary = summary.trim();
    let cut: String = summary.chars().take(NOTIFY_SUMMARY_CHARS).collect();
    let ellipsis = if cut.len() < summary.len() { "..." } else { "" };
    format!("An agent wants to: {cut}{ellipsis}")
}

/// Where events go: the app's windows, or a recorder in tests.
pub trait Emit: Send + Sync {
    /// Sends `payload` as event `name`.
    fn emit(&self, name: &str, payload: serde_json::Value);
    /// Whether a notification should be shown now: the user allows them
    /// and the main window is not in front.
    fn should_notify(&self) -> bool;
    /// Shows a Windows notification.
    fn notify(&self, title: &str, body: &str);
}

/// Sends `payload` as `name`; a payload that can't be serialised is
/// dropped with a log line.
pub fn send(emit: &dyn Emit, name: &str, payload: &impl Serialize) {
    match serde_json::to_value(payload) {
        Ok(value) => emit.emit(name, value),
        Err(error) => tracing::warn!(%error, event = name, "an agents event could not be sent"),
    }
}

impl Emit for tauri::AppHandle {
    fn emit(&self, name: &str, payload: serde_json::Value) {
        if let Err(error) = Emitter::emit(self, name, payload) {
            tracing::debug!(%error, event = name, "agents event not delivered");
        }
    }

    fn should_notify(&self) -> bool {
        let allowed = self
            .try_state::<SettingsStore>()
            .is_some_and(|store| store.get().desktop_notifications);
        if !allowed {
            return false;
        }
        let in_view = self.get_webview_window("main").is_some_and(|window| {
            window.is_visible().unwrap_or(true)
                && !window.is_minimized().unwrap_or(false)
                && window.is_focused().unwrap_or(true)
        });
        !in_view
    }

    fn notify(&self, title: &str, body: &str) {
        if let Err(error) = self.notification().builder().title(title).body(body).show() {
            tracing::debug!(%error, "desktop notification failed");
        }
    }
}

/// The engine's [`EngineEvents`], forwarded to an [`Emit`].
pub struct AppEvents<E: Emit>(pub E);

impl<E: Emit> EngineEvents for AppEvents<E> {
    fn plan_submitted(&self, plan: &Plan, interactive: bool) {
        send(
            &self.0,
            PLAN_SUBMITTED,
            &PlanSubmitted::of(plan, interactive),
        );
        if self.0.should_notify() {
            self.0.notify(NOTIFY_TITLE, &notify_body(&plan.summary));
        }
    }

    fn plan_decided(&self, plan_id: &PlanId, state: PlanState) {
        send(
            &self.0,
            PLAN_DECIDED,
            &PlanDecided {
                plan_id: plan_id.clone(),
                state,
            },
        );
    }

    fn step_started(&self, plan_id: &PlanId, index: u32) {
        send(
            &self.0,
            STEP,
            &StepEvent {
                plan_id: plan_id.clone(),
                index,
                phase: StepPhase::Started,
                error: None,
            },
        );
    }

    fn step_finished(&self, plan_id: &PlanId, index: u32, error: Option<&str>) {
        send(
            &self.0,
            STEP,
            &StepEvent {
                plan_id: plan_id.clone(),
                index,
                phase: StepPhase::Finished,
                error: error.map(str::to_string),
            },
        );
    }

    fn plan_finished(&self, plan_id: &PlanId, state: PlanState) {
        send(
            &self.0,
            PLAN_FINISHED,
            &PlanFinished {
                plan_id: plan_id.clone(),
                state,
            },
        );
    }

    fn undo_finished(&self, plan_id: &PlanId, index: u32, error: Option<&str>) {
        send(
            &self.0,
            UNDO_FINISHED,
            &UndoFinished {
                plan_id: plan_id.clone(),
                index,
                error: error.map(str::to_string),
            },
        );
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    use core_agents::{PlanDraft, Source, Step, Undoable};
    use serde_json::json;

    use super::*;

    /// Keeps what was emitted and notified.
    #[derive(Default)]
    pub(crate) struct Recorder {
        pub events: Mutex<Vec<(String, serde_json::Value)>>,
        pub notes: Mutex<Vec<(String, String)>>,
        pub background: AtomicBool,
    }

    impl Emit for Recorder {
        fn emit(&self, name: &str, payload: serde_json::Value) {
            self.events.lock().unwrap().push((name.into(), payload));
        }
        fn should_notify(&self) -> bool {
            self.background.load(Ordering::SeqCst)
        }
        fn notify(&self, title: &str, body: &str) {
            self.notes.lock().unwrap().push((title.into(), body.into()));
        }
    }

    pub(crate) fn plan() -> Plan {
        let draft = PlanDraft {
            summary: "Move 2 files from Downloads into Images".into(),
            steps: vec![Step {
                index: 0,
                kind: "files.move".into(),
                params: json!({"from": "C:\\secret-path\\a.png"}),
                describe: "Move a.png into Images".into(),
                risk: Risk::Medium,
                undoable: true,
            }],
            fingerprints: Vec::new(),
            needs_admin: false,
            undoable: Undoable::Yes,
        };
        Plan::new(
            draft,
            Source::External {
                client: "mcp".into(),
            },
            "files_move",
            json!({"paths": ["C:\\secret-path\\a.png"]}),
            1_000,
        )
        .unwrap()
    }

    #[test]
    fn plan_submitted_has_ids_and_summary_only() {
        let plan = plan();
        let value = serde_json::to_value(PlanSubmitted::of(&plan, true)).unwrap();
        assert_eq!(
            value,
            json!({
                "planId": plan.id.as_str(),
                "tool": "files_move",
                "summary": "Move 2 files from Downloads into Images",
                "actor": "mcp:mcp",
                "stepCount": 1,
                "needsAdmin": false,
                "risk": "medium",
                "createdMs": 1000,
                "expiresMs": plan.expires_ms,
                "interactive": true,
            })
        );
        assert!(!value.to_string().contains("secret-path"));
    }

    #[test]
    fn every_event_has_its_name_and_shape() {
        let recorder = Recorder::default();
        let events = AppEvents(recorder);
        let plan = plan();
        let id = plan.id.clone();
        events.plan_submitted(&plan, true);
        events.plan_decided(&id, PlanState::Approved);
        events.step_started(&id, 0);
        events.step_finished(&id, 0, Some("It changed."));
        events.plan_finished(&id, PlanState::Failed);
        events.undo_finished(&id, 0, None);
        let got = events.0.events.lock().unwrap().clone();
        let names: Vec<&str> = got.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(
            names,
            [
                PLAN_SUBMITTED,
                PLAN_DECIDED,
                STEP,
                STEP,
                PLAN_FINISHED,
                UNDO_FINISHED
            ]
        );
        let pid = id.as_str();
        assert_eq!(got[1].1, json!({"planId": pid, "state": "approved"}));
        assert_eq!(
            got[2].1,
            json!({"planId": pid, "index": 0, "phase": "started", "error": null})
        );
        assert_eq!(
            got[3].1,
            json!({"planId": pid, "index": 0, "phase": "finished", "error": "It changed."})
        );
        assert_eq!(got[4].1, json!({"planId": pid, "state": "failed"}));
        assert_eq!(got[5].1, json!({"planId": pid, "index": 0, "error": null}));
        // The window was in front: no notification.
        assert!(events.0.notes.lock().unwrap().is_empty());
    }

    #[test]
    fn a_plan_in_the_background_notifies() {
        let recorder = Recorder::default();
        recorder.background.store(true, Ordering::SeqCst);
        let events = AppEvents(recorder);
        events.plan_submitted(&plan(), false);
        let notes = events.0.notes.lock().unwrap().clone();
        assert_eq!(
            notes,
            [(
                NOTIFY_TITLE.to_string(),
                "An agent wants to: Move 2 files from Downloads into Images".to_string()
            )]
        );
    }

    #[test]
    fn long_summaries_are_cut() {
        let body = notify_body(&"é".repeat(500));
        assert!(body.ends_with("..."));
        assert_eq!(body.chars().filter(|c| *c == 'é').count(), 200);
        assert_eq!(notify_body("  Sort  "), "An agent wants to: Sort");
    }
}
