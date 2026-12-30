// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The engine's audit records, written to the app's own audit log
//! (ADR-011).
//!
//! [`AppAudit`] implements `core_agents`' [`AuditSink`] on top of
//! [`AuditService`]: the operation (`agents.<tool>`) and the actor
//! (`agent:<runner>:<run-id>`, `mcp:<client>` or `user`) come from the
//! engine, the phase is `end`, the risk is `low`/`medium`/`high`, and the
//! target is the hashed operation name, since the engine keeps paths out of
//! its audit records.

use core_agents::Risk;
use core_agents::engine::{AuditOutcome as AgentOutcome, AuditSink};
use core_model::{AuditOutcome, Privilege};
use tauri::Manager;

use crate::audit::AuditService;

/// Where the audit service is found: the app's managed state, or (in
/// tests) a service opened on a temp folder.
pub trait AuditTarget: Send + Sync {
    /// Calls `write` with the audit service, if there is one.
    fn with_audit(&self, write: &mut dyn FnMut(&AuditService));
}

impl AuditTarget for tauri::AppHandle {
    fn with_audit(&self, write: &mut dyn FnMut(&AuditService)) {
        if let Some(audit) = self.try_state::<AuditService>() {
            write(&audit);
        }
    }
}

impl AuditTarget for AuditService {
    fn with_audit(&self, write: &mut dyn FnMut(&AuditService)) {
        write(self);
    }
}

/// The audit log's word for a risk.
pub fn risk_label(risk: Risk) -> &'static str {
    match risk {
        Risk::Low => "low",
        Risk::Medium => "medium",
        Risk::High => "high",
    }
}

/// The audit log's outcome for the engine's.
pub fn outcome(outcome: AgentOutcome) -> AuditOutcome {
    match outcome {
        AgentOutcome::Success => AuditOutcome::Success,
        AgentOutcome::Failure => AuditOutcome::Failure,
        AgentOutcome::Cancelled => AuditOutcome::Cancelled,
        AgentOutcome::Denied => AuditOutcome::Denied,
    }
}

/// The engine's [`AuditSink`], writing to the app's audit log.
pub struct AppAudit<T: AuditTarget>(pub T);

impl<T: AuditTarget> AuditSink for AppAudit<T> {
    fn record(
        &self,
        operation: &str,
        actor: &str,
        privilege_elevated: bool,
        result: AgentOutcome,
        risk: Risk,
        detail: String,
    ) {
        let privilege = if privilege_elevated {
            Privilege::Elevated
        } else {
            Privilege::Standard
        };
        self.0.with_audit(&mut |audit| {
            audit.record(
                operation,
                "end",
                actor,
                privilege,
                outcome(result),
                audit.hash_path(operation),
                risk_label(risk),
                detail.clone(),
            );
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let folder =
            std::env::temp_dir().join(format!("app-agents-audit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn engine_records_carry_their_actor_risk_and_privilege() {
        let folder = scratch("sink");
        let service = AuditService::open(&folder).unwrap();
        let sink = AppAudit(service);
        sink.record(
            "agents.files_move",
            "mcp:mcp",
            false,
            AgentOutcome::Success,
            Risk::Medium,
            "Moved 3 files.".into(),
        );
        sink.record(
            "agents.system_service_stop",
            "agent:claude-code:0b6c3c8e-3c43-4d55-9a7e-8f1f2b1e4d20",
            true,
            AgentOutcome::Denied,
            Risk::High,
            "Denied.".into(),
        );
        let entries = sink.0.recent_of("agents.", 10);
        assert_eq!(entries.len(), 2);
        let moved = entries
            .iter()
            .find(|entry| entry.operation == "agents.files_move")
            .unwrap();
        assert_eq!(moved.actor, "mcp:mcp");
        assert_eq!(moved.phase, "end");
        assert_eq!(moved.risk, "medium");
        assert_eq!(moved.privilege, Privilege::Standard);
        assert_eq!(moved.outcome, AuditOutcome::Success);
        assert_eq!(moved.target_hash, sink.0.hash_path("agents.files_move"));
        let stopped = entries
            .iter()
            .find(|entry| entry.operation == "agents.system_service_stop")
            .unwrap();
        assert!(stopped.actor.starts_with("agent:claude-code:"));
        assert_eq!(stopped.risk, "high");
        assert_eq!(stopped.privilege, Privilege::Elevated);
        assert_eq!(stopped.outcome, AuditOutcome::Denied);
        drop(sink);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn the_app_s_own_records_stay_user() {
        let folder = scratch("user");
        let service = AuditService::open(&folder).unwrap();
        service.record(
            "clean.execute",
            "end",
            "user",
            Privilege::Standard,
            AuditOutcome::Success,
            service.hash_path("x"),
            "low",
            "ok".into(),
        );
        let entries = service.recent_of("clean.", 10);
        assert_eq!(entries[0].actor, "user");
        drop(service);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn risks_and_outcomes_map_one_to_one() {
        assert_eq!(risk_label(Risk::Low), "low");
        assert_eq!(risk_label(Risk::Medium), "medium");
        assert_eq!(risk_label(Risk::High), "high");
        assert_eq!(outcome(AgentOutcome::Cancelled), AuditOutcome::Cancelled);
        assert_eq!(outcome(AgentOutcome::Failure), AuditOutcome::Failure);
    }
}
