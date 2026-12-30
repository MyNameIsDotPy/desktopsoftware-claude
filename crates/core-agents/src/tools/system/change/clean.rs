// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! `system_clean` and its step `system.clean`: clean cleaner categories
//! into the app's quarantine, as the Cleaner page does (`core_cleaner::plan`
//! then `execute`). One step per category; categories that need
//! administrator rights (`requires_admin()`) run in the elevated helper.
//! Undo restores the step's files from the quarantine.
//!
//! The Recycle Bin is refused: emptying it can't be undone.
//!
//! The approved step names its category and the time it was planned. At run
//! time the cleaner's dry run is made again *as of that time*, so only files
//! that were already old enough when the user saw the plan are taken, and
//! never more files than the plan showed.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use core_model::{CleanStatus, CleanTarget};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::super::args::Args;
use super::super::format::{bytes, plural};
use super::{
    Planned, SystemActions, SystemChangeEnv, change_spec, finish, journal, kinds, now_ms, params,
    record,
};
use crate::error::ToolError;
use crate::plan::Step;
use crate::step::StepHandler;
use crate::tool::{Tool, ToolCtx, ToolOutcome, ToolSpec};

/// The most files one step quarantines; its undo record (the quarantine ids)
/// must fit in one message to and from the elevated helper (1 MB).
pub const MAX_CLEAN_FILES: usize = 10_000;

/// The category ids agents use: the cleaner's own slugs.
fn slugs() -> Vec<&'static str> {
    CleanTarget::ALL.iter().map(|t| t.slug()).collect()
}

fn refuse_recycle_bin() -> ToolError {
    ToolError::Failed(
        "Emptying the Recycle Bin can't be undone, so agents never do it; the user can empty it \
         on the Cleaner page."
            .into(),
    )
}

/// Thousands with commas (`12,345`).
fn count(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `system_clean`.
pub struct CleanTool {
    spec: ToolSpec,
    actions: Arc<dyn SystemActions>,
}

impl CleanTool {
    /// The tool over `actions`.
    pub fn new(actions: Arc<dyn SystemActions>) -> Self {
        Self {
            spec: change_spec(
                "system_clean",
                "Clean cleaner categories",
                "Proposes to clean cleaner categories (ids from `system_cleaner_scan`): their \
                 files older than an hour are moved into the app's quarantine, from which the \
                 step can be undone for 30 days. Windows folders (Windows temp, Prefetch, \
                 Windows Update...) need administrator rights. The Recycle Bin is refused, since \
                 emptying it can't be undone. At most 10,000 files per category per plan. \
                 Nothing changes until the user allows the plan.",
                true,
                json!({
                    "type": "object",
                    "properties": {
                        "categories": {
                            "type": "array",
                            "items": { "type": "string", "enum": slugs() },
                            "minItems": 1,
                            "uniqueItems": true,
                            "description": "The categories to clean."
                        }
                    },
                    "required": ["categories"],
                    "additionalProperties": false
                }),
            ),
            actions,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CleanParams {
    category: CleanTarget,
    /// When the plan was made: the run takes only files that were old
    /// enough then.
    planned_at_ms: i64,
    /// Files the plan showed (at most [`MAX_CLEAN_FILES`]); the run takes no more.
    files: usize,
    /// Their size.
    bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CleanJournal {
    category: CleanTarget,
    /// The quarantine entries of the files moved.
    restore_ids: Vec<String>,
    freed_bytes: u64,
    /// Files that could not be moved (in use, gone...).
    failed: usize,
}

impl Tool for CleanTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: serde_json::Value) -> Result<ToolOutcome, ToolError> {
        let parsed = Args::parse(args, &["categories"])?;
        let picked = parsed
            .choice_list("categories", &slugs())?
            .ok_or_else(|| ToolError::InvalidArgs("\"categories\" is required.".into()))?;
        let targets: Vec<CleanTarget> = picked
            .iter()
            .filter_map(|slug| CleanTarget::ALL.into_iter().find(|t| t.slug() == *slug))
            .collect();
        if targets.contains(&CleanTarget::RecycleBin) {
            return Err(refuse_recycle_bin());
        }
        let mut steps = Vec::new();
        let mut seen = Vec::new();
        let mut total = 0u64;
        for target in targets {
            ctx.check_cancelled()?;
            let plan = self.actions.clean_plan(target, ctx.now_ms);
            let taken = plan.files.len().min(MAX_CLEAN_FILES);
            let size: u64 = plan.files.iter().take(taken).map(|f| f.size_bytes).sum();
            seen.push(json!({
                "id": target.slug(),
                "files": plan.files.len(),
                "bytes": plan.total_bytes,
                "runningApps": plan.running_apps,
            }));
            if taken == 0 {
                continue;
            }
            total += size;
            let admin = target.requires_admin();
            let mut describe = if taken < plan.files.len() {
                format!(
                    "Move the first {} of {} files ({}) of \"{}\" to the quarantine",
                    count(taken),
                    count(plan.files.len()),
                    bytes(size),
                    target.label()
                )
            } else {
                format!(
                    "Move {} ({}) of \"{}\" to the quarantine",
                    plural(taken, "file", "files"),
                    bytes(size),
                    target.label()
                )
            };
            if admin {
                describe.push_str(" (needs administrator rights)");
            }
            if !plan.running_apps.is_empty() {
                describe.push_str(&format!(
                    "; files {} holds open are skipped",
                    plan.running_apps.join(", ")
                ));
            }
            steps.push(Planned::new(
                kinds::CLEAN,
                CleanParams {
                    category: target,
                    planned_at_ms: ctx.now_ms,
                    files: taken,
                    bytes: size,
                },
                describe,
                admin,
                true,
            )?);
        }
        let summary = match steps.as_slice() {
            [only] => only.describe.clone(),
            _ => format!(
                "Clean {} categories ({}) into the quarantine",
                steps.len(),
                bytes(total)
            ),
        };
        finish(
            summary,
            steps,
            "Nothing to clean in these categories.".into(),
            json!({ "categories": seen }),
        )
    }
}

/// Runs `system.clean` steps.
pub struct CleanHandler {
    actions: Arc<dyn SystemActions>,
    env: Arc<SystemChangeEnv>,
}

impl CleanHandler {
    /// The handler over `actions`, with the app's data folder in `env`.
    pub fn new(actions: Arc<dyn SystemActions>, env: Arc<SystemChangeEnv>) -> Self {
        Self { actions, env }
    }
}

/// Whether a quarantine id has the cleaner's shape (`<ms>-<hex>-<n>`), so
/// it can't name a path.
fn is_quarantine_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_digit() || c.is_ascii_lowercase() || c == '-')
}

/// Whether `path` lies inside one of `roots` (the category's folders).
fn inside(path: &str, roots: &[std::path::PathBuf]) -> bool {
    let Ok(path) = core_cleaner::paths::normalize(Path::new(path)) else {
        return false;
    };
    roots.iter().any(|root| {
        core_cleaner::paths::normalize(root)
            .is_ok_and(|root| core_cleaner::paths::is_within(&path, &root))
    })
}

impl StepHandler for CleanHandler {
    fn kind(&self) -> &'static str {
        kinds::CLEAN
    }

    fn needs_admin(&self, step: &Step) -> bool {
        params::<CleanParams>(step).is_ok_and(|p| p.category.requires_admin())
    }

    fn run(&self, ctx: &ToolCtx, step: &Step) -> Result<serde_json::Value, ToolError> {
        ctx.check_cancelled()?;
        let p: CleanParams = params(step)?;
        if p.category == CleanTarget::RecycleBin {
            return Err(refuse_recycle_bin());
        }
        self.env.check_data_dir()?;
        // The dry run as of the planning time: only files that were old
        // enough when the user saw the plan, and no more than it showed.
        let mut plan = self.actions.clean_plan(p.category, p.planned_at_ms);
        plan.files.truncate(p.files.min(MAX_CLEAN_FILES));
        plan.total_bytes = plan.files.iter().map(|f| f.size_bytes).sum();
        if plan.files.is_empty() {
            return record(CleanJournal {
                category: p.category,
                restore_ids: Vec::new(),
                freed_bytes: 0,
                failed: 0,
            });
        }
        let report = self
            .actions
            .clean_execute(&plan, &self.env.quarantine_dir(), now_ms());
        let restore_ids: Vec<String> = report
            .receipts
            .iter()
            .filter_map(|r| r.restore_id.clone())
            .collect();
        let failures: Vec<&str> = report
            .receipts
            .iter()
            .filter_map(|r| match &r.status {
                CleanStatus::Failed { error } => Some(error.as_str()),
                _ => None,
            })
            .collect();
        if restore_ids.is_empty() && !failures.is_empty() {
            return Err(ToolError::Failed(format!(
                "None of the {} files of \"{}\" could be moved to the quarantine: {}",
                count(failures.len()),
                p.category.label(),
                failures[0]
            )));
        }
        record(CleanJournal {
            category: p.category,
            restore_ids,
            freed_bytes: report.freed_bytes,
            failed: failures.len(),
        })
    }

    fn undo(&self, ctx: &ToolCtx, step: &Step, data: &serde_json::Value) -> Result<(), ToolError> {
        ctx.check_cancelled()?;
        let p: CleanParams = params(step)?;
        let j: CleanJournal = journal(data)?;
        if j.category != p.category {
            return Err(ToolError::Failed(
                "The undo record belongs to another category.".into(),
            ));
        }
        self.env.check_data_dir()?;
        let quarantine = self.env.quarantine_dir();
        let entries: HashMap<String, String> = self
            .actions
            .quarantine_entries(&quarantine)
            .into_iter()
            .map(|e| (e.id, e.original_path))
            .collect();
        let roots = self.actions.clean_roots(p.category);
        // Check everything first: a quarantine note that points outside the
        // category's folders was not written by this step.
        let mut present = Vec::new();
        let mut missing = 0usize;
        for id in &j.restore_ids {
            if !is_quarantine_id(id) {
                return Err(ToolError::Failed(format!(
                    "The undo record has an invalid quarantine id; nothing was restored ({id})."
                )));
            }
            match entries.get(id) {
                None => missing += 1,
                Some(original) if !inside(original, &roots) => {
                    return Err(ToolError::Failed(format!(
                        "A quarantined file would go back outside \"{}\" ({original}); nothing was restored.",
                        p.category.label()
                    )));
                }
                Some(_) => present.push(id),
            }
        }
        let mut failed: Vec<String> = Vec::new();
        for id in present {
            ctx.check_cancelled()?;
            if let Err(error) = self.actions.quarantine_restore(&quarantine, id) {
                failed.push(error);
            }
        }
        let total = j.restore_ids.len();
        let restored = total - missing - failed.len();
        if missing == 0 && failed.is_empty() {
            return Ok(());
        }
        let mut message = format!("Restored {} of {} files", count(restored), count(total));
        if missing > 0 {
            message.push_str(&format!(
                "; {} are no longer in the quarantine (restored or emptied already)",
                count(missing)
            ));
        }
        if let Some(first) = failed.first() {
            message.push_str(&format!(
                "; {} could not be restored: {first}",
                count(failed.len())
            ));
        }
        message.push('.');
        Err(ToolError::Failed(message))
    }

    fn agent_result(&self, _step: &Step, data: &serde_json::Value) -> Option<serde_json::Value> {
        let j: CleanJournal = journal(data).ok()?;
        Some(json!({
            "category": j.category.slug(),
            "quarantined": j.restore_ids.len(),
            "freedBytes": j.freed_bytes,
            "failed": j.failed,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::super::fake::{
        Fake, HOUR, PLANNED_AT, ctx, needs_admin, nothing, plan, registry, run, undo,
    };
    use super::*;
    use crate::plan::Undoable;
    use crate::tool::Risk;
    use core_model::PlannedFile;

    #[test]
    fn planning_changes_nothing_and_marks_admin_categories() {
        let (registry, fake, dir) = registry(Fake::default());
        let draft = plan(
            &registry,
            "system_clean",
            json!({ "categories": ["user-temp", "windows-temp"] }),
        );
        assert!(fake.changes().is_empty());
        assert!(!dir.0.join("quarantine").exists());
        assert_eq!(draft.steps.len(), 2);
        assert_eq!(
            draft.steps[0].describe,
            "Move 2 files (300 B) of \"User temporary files\" to the quarantine"
        );
        assert!(!needs_admin(&registry, &draft.steps[0]));
        assert_eq!(draft.steps[0].risk, Risk::Medium);
        assert!(needs_admin(&registry, &draft.steps[1]));
        assert_eq!(draft.steps[1].risk, Risk::High);
        assert!(
            draft.steps[1]
                .describe
                .ends_with("(needs administrator rights)")
        );
        assert!(draft.needs_admin);
        assert_eq!(draft.undoable, Undoable::Yes);
    }

    #[test]
    fn run_quarantines_and_undo_restores() {
        let (registry, fake, _dir) = registry(Fake::default());
        let draft = plan(
            &registry,
            "system_clean",
            json!({ "categories": ["user-temp"] }),
        );
        let step = &draft.steps[0];
        let data = run(&registry, step).unwrap();
        assert_eq!(data["restoreIds"].as_array().unwrap().len(), 2);
        assert_eq!(data["freedBytes"], 300);
        let shown = registry
            .step_handler(kinds::CLEAN)
            .unwrap()
            .agent_result(step, &data)
            .unwrap();
        assert_eq!(shown["quarantined"], 2);
        assert!(shown.get("restoreIds").is_none());
        undo(&registry, step, &data).unwrap();
        assert!(fake.quarantine.lock().unwrap().is_empty());
        let changes = fake.changes();
        assert_eq!(changes.len(), 4, "{changes:?}");
        assert!(changes[2].starts_with("restore "));
    }

    #[test]
    fn the_run_takes_no_file_that_was_too_new_when_planned() {
        let (registry, fake, _dir) = registry(Fake::default());
        let draft = plan(
            &registry,
            "system_clean",
            json!({ "categories": ["user-temp"] }),
        );
        // A file that became old enough only after the plan was shown, and
        // one that turned up with an old date: neither is more than approved.
        fake.files.lock().unwrap().extend([
            (
                CleanTarget::UserTemp,
                PlannedFile {
                    path: r"C:\Users\me\AppData\Local\Temp\new.tmp".into(),
                    size_bytes: 5,
                    modified_ms: PLANNED_AT - HOUR / 2,
                },
            ),
            (
                CleanTarget::UserTemp,
                PlannedFile {
                    path: r"C:\Users\me\AppData\Local\Temp\zz-old.tmp".into(),
                    size_bytes: 5,
                    modified_ms: PLANNED_AT - 3 * HOUR,
                },
            ),
        ]);
        let data = run(&registry, &draft.steps[0]).unwrap();
        assert_eq!(data["restoreIds"].as_array().unwrap().len(), 2);
        assert!(!fake.changes().iter().any(|c| c.contains("new.tmp")));
    }

    #[test]
    fn the_recycle_bin_is_refused() {
        let (registry, fake, _dir) = registry(Fake::default());
        let error = registry
            .call(
                "system_clean",
                &ctx(),
                json!({ "categories": ["user-temp", "recycle-bin"] }),
            )
            .unwrap_err();
        assert!(error.to_string().contains("can't be undone"), "{error}");
        let step = Step {
            index: 0,
            kind: kinds::CLEAN.into(),
            params: json!({
                "category": "recycleBin", "plannedAtMs": PLANNED_AT, "files": 1, "bytes": 1
            }),
            describe: String::new(),
            risk: Risk::High,
            undoable: true,
        };
        let error = run(&registry, &step).unwrap_err();
        assert!(error.to_string().contains("Recycle Bin"), "{error}");
        assert!(fake.changes().is_empty());
    }

    #[test]
    fn undo_refuses_quarantine_notes_outside_the_category() {
        let (registry, fake, _dir) = registry(Fake::default());
        let draft = plan(
            &registry,
            "system_clean",
            json!({ "categories": ["user-temp"] }),
        );
        let data = run(&registry, &draft.steps[0]).unwrap();
        // Someone rewrote a quarantine note to send the file elsewhere.
        fake.quarantine.lock().unwrap()[0].original_path = r"C:\Windows\System32\evil.dll".into();
        let error = undo(&registry, &draft.steps[0], &data).unwrap_err();
        assert!(
            error.to_string().contains("nothing was restored"),
            "{error}"
        );
        assert_eq!(fake.changes().len(), 2, "nothing restored");
        // A record with a path for an id is refused too.
        let mut bad = data.clone();
        bad["restoreIds"][0] = json!(r"..\..\x");
        let error = undo(&registry, &draft.steps[0], &bad).unwrap_err();
        assert!(
            error.to_string().contains("invalid quarantine id"),
            "{error}"
        );
    }

    #[test]
    fn undo_reports_files_no_longer_in_the_quarantine() {
        let (registry, fake, _dir) = registry(Fake::default());
        let draft = plan(
            &registry,
            "system_clean",
            json!({ "categories": ["user-temp"] }),
        );
        let data = run(&registry, &draft.steps[0]).unwrap();
        fake.quarantine.lock().unwrap().remove(0);
        let error = undo(&registry, &draft.steps[0], &data).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Restored 1 of 2 files; 1 are no longer in the quarantine (restored or emptied already)."
        );
    }

    #[test]
    fn nothing_to_clean_and_bad_categories() {
        let (registry, fake, _dir) = registry(Fake::default());
        let summary = nothing(
            &registry,
            "system_clean",
            json!({ "categories": ["dev-caches"] }),
        );
        assert_eq!(summary, "Nothing to clean in these categories.");
        for args in [
            json!({}),
            json!({ "categories": [] }),
            json!({ "categories": ["c-drive"] }),
        ] {
            assert!(registry.call("system_clean", &ctx(), args).is_err());
        }
        assert!(fake.changes().is_empty());
    }

    #[test]
    fn a_large_category_is_cut_to_the_step_limit() {
        let fake = Fake::default();
        {
            let mut files = fake.files.lock().unwrap();
            files.clear();
            for i in 0..(MAX_CLEAN_FILES + 5) {
                files.push((
                    CleanTarget::UserTemp,
                    PlannedFile {
                        path: format!(r"C:\Users\me\AppData\Local\Temp\{i}.tmp"),
                        size_bytes: 1,
                        modified_ms: PLANNED_AT - 2 * HOUR,
                    },
                ));
            }
        }
        let (registry, _fake, _dir) = registry(fake);
        let draft = plan(
            &registry,
            "system_clean",
            json!({ "categories": ["user-temp"] }),
        );
        assert!(
            draft.steps[0]
                .describe
                .starts_with("Move the first 10,000 of 10,005 files"),
            "{}",
            draft.steps[0].describe
        );
        assert_eq!(draft.steps[0].params["files"], MAX_CLEAN_FILES);
        assert_eq!(count(1_234_567), "1,234,567");
    }
}
