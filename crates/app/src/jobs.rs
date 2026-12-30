// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Long-running work as observable jobs.
//!
//! A command that may take more than a moment wraps its work in a
//! [`JobHandle`]: the frontend gets `job://progress` while it runs and one
//! `job://done` when it ends (feeding toasts and the notification center,
//! with an optional undo). If the window is not focused at the end, a
//! Windows toast is shown too, when the user allows it.
//!
//! A job can opt in to cancellation with [`Jobs::begin_cancellable`]: its
//! progress events then say `cancellable`, the frontend offers a Cancel
//! button, and `job_cancel` sets the job's flag. The work checks
//! [`JobHandle::is_cancelled`] (or shares [`JobHandle::cancel_flag`]) and
//! stops at the next safe point; a cancelled job ends with
//! [`JobHandle::finish_cancelled`]. Plain [`Jobs::begin`] jobs cannot be
//! cancelled.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_notification::NotificationExt;

use crate::settings::SettingsStore;

/// Event carrying [`JobProgress`] (matches the frontend constant).
pub const JOB_PROGRESS_EVENT: &str = "job://progress";
/// Event carrying [`JobDone`] (matches the frontend constant).
pub const JOB_DONE_EVENT: &str = "job://done";

/// Summary of a job that stopped because the user cancelled it. The
/// frontend's `wasCancelled` recognises the word "cancelled".
pub const CANCELLED_SUMMARY: &str = "Cancelled before it finished.";

/// Hands out job ids and keeps the cancel flags of cancellable jobs;
/// managed as Tauri state.
#[derive(Debug, Default)]
pub struct Jobs {
    next: AtomicU64,
    cancels: CancelRegistry,
}

impl Jobs {
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts a job and announces it with an indeterminate progress event.
    /// The job cannot be cancelled; see [`Jobs::begin_cancellable`].
    pub fn begin(
        &self,
        app: &AppHandle,
        kind: &'static str,
        title: impl Into<String>,
    ) -> JobHandle {
        self.start(app, kind, title.into(), false)
    }

    /// Starts a job the user can cancel with `job_cancel`. The work must
    /// check [`JobHandle::is_cancelled`] and end with
    /// [`JobHandle::finish_cancelled`] when it stops early.
    pub fn begin_cancellable(
        &self,
        app: &AppHandle,
        kind: &'static str,
        title: impl Into<String>,
    ) -> JobHandle {
        self.start(app, kind, title.into(), true)
    }

    fn start(
        &self,
        app: &AppHandle,
        kind: &'static str,
        title: String,
        cancellable: bool,
    ) -> JobHandle {
        let id = self.next_id();
        let cancel = cancellable.then(|| self.cancels.register(&id));
        let handle = JobHandle {
            app: app.clone(),
            id,
            kind,
            title,
            cancel,
        };
        handle.progress(None, "Starting…");
        handle
    }

    fn next_id(&self) -> String {
        // The history of notifications outlives the app, so a number alone
        // would name jobs of earlier runs, too.
        format!(
            "job-{}-{}",
            std::process::id(),
            core_cleaner::now_ms() + self.next.fetch_add(1, Ordering::Relaxed) as i64
        )
    }

    /// Signals the running cancellable job `id` to stop. `Ok(true)` when a
    /// job was signalled, `Ok(false)` when no such job is running (it has
    /// finished, never existed, or cannot be cancelled).
    pub fn cancel(&self, id: &str) -> Result<bool, String> {
        if !is_job_id(id) {
            return Err("That is not the id of a job.".into());
        }
        Ok(self.cancels.signal(id))
    }
}

/// Asks a running cancellable job to stop. Returns true when a job was
/// signalled; the job then ends on its own with a "cancelled" summary.
#[tauri::command]
pub fn job_cancel(jobs: State<'_, Jobs>, id: String) -> Result<bool, String> {
    jobs.cancel(&id)
}

/// True for ids shaped the way [`Jobs`] makes them: `job-<pid>-<number>`.
fn is_job_id(id: &str) -> bool {
    let digits = |part: &str| {
        !part.is_empty() && part.len() <= 20 && part.bytes().all(|b| b.is_ascii_digit())
    };
    id.strip_prefix("job-")
        .and_then(|rest| rest.split_once('-'))
        .is_some_and(|(pid, number)| digits(pid) && digits(number))
}

/// Cancel flags of the running cancellable jobs, by job id.
#[derive(Debug, Default, Clone)]
struct CancelRegistry {
    flags: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
}

impl CancelRegistry {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Arc<AtomicBool>>> {
        // A panic elsewhere leaves the map itself intact.
        self.flags
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn register(&self, id: &str) -> CancelEntry {
        let flag = Arc::new(AtomicBool::new(false));
        self.lock().insert(id.to_owned(), flag.clone());
        CancelEntry {
            registry: self.clone(),
            id: id.to_owned(),
            flag,
        }
    }

    fn signal(&self, id: &str) -> bool {
        match self.lock().get(id) {
            Some(flag) => {
                flag.store(true, Ordering::SeqCst);
                true
            }
            None => false,
        }
    }

    #[cfg(test)]
    fn contains(&self, id: &str) -> bool {
        self.lock().contains_key(id)
    }
}

/// A job's place in the [`CancelRegistry`]; removes itself when dropped.
#[derive(Debug)]
struct CancelEntry {
    registry: CancelRegistry,
    id: String,
    flag: Arc<AtomicBool>,
}

impl Drop for CancelEntry {
    fn drop(&mut self) {
        let mut flags = self.registry.lock();
        // Only this entry's own flag, never a later job's with the same id.
        if flags
            .get(&self.id)
            .is_some_and(|flag| Arc::ptr_eq(flag, &self.flag))
        {
            flags.remove(&self.id);
        }
    }
}

/// How the frontend can undo a finished job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum JobUndo {
    /// Restore these quarantine entries.
    QuarantineRestore { ids: Vec<String> },
    /// Revert these debloat items from their registry backups.
    DebloatRevert { item_ids: Vec<String> },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobProgress {
    pub id: String,
    pub kind: &'static str,
    pub title: String,
    /// 0-100, or `None` while the amount of work is unknown.
    pub percent: Option<f32>,
    pub message: String,
    /// The job was started with [`Jobs::begin_cancellable`].
    pub cancellable: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobDone {
    pub id: String,
    pub kind: &'static str,
    pub title: String,
    pub ok: bool,
    pub summary: String,
    pub undo: Option<JobUndo>,
    pub finished_at_ms: i64,
}

/// One running job. Dropping it without [`JobHandle::finish`] is a bug in
/// the caller; the frontend then times the job out.
#[derive(Debug)]
pub struct JobHandle {
    app: AppHandle,
    id: String,
    kind: &'static str,
    title: String,
    /// Set for cancellable jobs; dropping it unregisters the job.
    cancel: Option<CancelEntry>,
}

impl JobHandle {
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The flag `job_cancel` sets, for work that runs apart from the handle
    /// (a callback, another thread). `None` for jobs that cannot be cancelled.
    pub fn cancel_flag(&self) -> Option<Arc<AtomicBool>> {
        self.cancel.as_ref().map(|entry| entry.flag.clone())
    }

    /// True once the user has asked this job to stop. Always false for jobs
    /// started with [`Jobs::begin`].
    pub fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|entry| entry.flag.load(Ordering::SeqCst))
    }

    /// Ends a job that stopped because it was cancelled: not ok, with
    /// [`CANCELLED_SUMMARY`], no undo.
    pub fn finish_cancelled(self) {
        self.finish(false, CANCELLED_SUMMARY, None);
    }

    pub fn progress(&self, percent: Option<f32>, message: impl Into<String>) {
        let payload = JobProgress {
            id: self.id.clone(),
            kind: self.kind,
            title: self.title.clone(),
            percent: percent.map(|p| p.clamp(0.0, 100.0)),
            message: message.into(),
            cancellable: self.cancel.is_some(),
        };
        let _ = self.app.emit(JOB_PROGRESS_EVENT, payload);
    }

    pub fn finish(self, ok: bool, summary: impl Into<String>, undo: Option<JobUndo>) {
        // Unregister first: a cancel that arrives after the end finds nothing.
        drop(self.cancel);
        let summary = summary.into();
        let payload = JobDone {
            id: self.id,
            kind: self.kind,
            title: self.title.clone(),
            ok,
            summary: summary.clone(),
            undo,
            finished_at_ms: core_cleaner::now_ms(),
        };
        let _ = self.app.emit(JOB_DONE_EVENT, payload);
        notify_if_backgrounded(&self.app, &self.title, &summary);
    }
}

/// Shows a Windows toast when the user is looking at something else.
fn notify_if_backgrounded(app: &AppHandle, title: &str, body: &str) {
    let allowed = app
        .try_state::<SettingsStore>()
        .is_some_and(|store| store.get().desktop_notifications);
    if !allowed {
        return;
    }
    let focused = app
        .get_webview_window("main")
        .and_then(|window| window.is_focused().ok())
        .unwrap_or(true);
    if focused {
        return;
    }
    if let Err(error) = app.notification().builder().title(title).body(body).show() {
        tracing::debug!(%error, "desktop notification failed");
    }
}

/// Runs blocking work on a worker thread so the UI thread never stalls.
pub async fn blocking<T, F>(work: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|error| format!("background task failed: {error}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_serializes_with_camel_case_tag_and_fields() {
        let undo = JobUndo::DebloatRevert {
            item_ids: vec!["a".into()],
        };
        let json = serde_json::to_string(&undo).unwrap();
        assert_eq!(json, r#"{"kind":"debloatRevert","itemIds":["a"]}"#);
        let restore = JobUndo::QuarantineRestore { ids: vec![] };
        assert_eq!(
            serde_json::to_string(&restore).unwrap(),
            r#"{"kind":"quarantineRestore","ids":[]}"#
        );
    }

    #[test]
    fn progress_serializes_cancellable_in_camel_case() {
        let progress = JobProgress {
            id: "job-1-2".into(),
            kind: "test",
            title: "Test".into(),
            percent: None,
            message: String::new(),
            cancellable: true,
        };
        let json = serde_json::to_value(&progress).unwrap();
        assert_eq!(json["cancellable"], serde_json::Value::Bool(true));
    }

    #[test]
    fn job_ids_are_validated_in_the_format_they_are_made() {
        let jobs = Jobs::new();
        assert!(is_job_id(&jobs.next_id()));
        assert!(is_job_id("job-1234-1767052800000"));
        for bad in [
            "",
            "job-",
            "job-1",
            "job-1-",
            "job--2",
            "job-a-2",
            "job-1-2-3",
            "task-1-2",
            "job-1-2 ",
        ] {
            assert!(!is_job_id(bad), "{bad:?}");
            assert!(jobs.cancel(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn only_registered_jobs_can_be_signalled() {
        let jobs = Jobs::new();
        // Plain jobs never enter the registry, so their ids are unknown.
        assert_eq!(jobs.cancel("job-1-2"), Ok(false));
        let entry = jobs.cancels.register("job-1-3");
        assert!(!entry.flag.load(Ordering::SeqCst));
        assert_eq!(jobs.cancel("job-1-3"), Ok(true));
        assert!(entry.flag.load(Ordering::SeqCst));
        // Signalling again is harmless and still reports the running job.
        assert_eq!(jobs.cancel("job-1-3"), Ok(true));
        assert_eq!(jobs.cancel("job-1-2"), Ok(false));
    }

    #[test]
    fn entries_are_removed_when_the_job_finishes_or_its_handle_drops() {
        let jobs = Jobs::new();
        let finished = jobs.cancels.register("job-1-4");
        let dropped = jobs.cancels.register("job-1-5");
        assert!(jobs.cancels.contains("job-1-4") && jobs.cancels.contains("job-1-5"));
        // `JobHandle::finish` drops its entry before announcing the end.
        drop(finished);
        assert!(!jobs.cancels.contains("job-1-4"));
        assert_eq!(jobs.cancel("job-1-4"), Ok(false));
        {
            let _handle_going_out_of_scope = dropped;
        }
        assert!(!jobs.cancels.contains("job-1-5"));
        assert_eq!(jobs.cancel("job-1-5"), Ok(false));
    }

    #[test]
    fn a_stale_entry_never_removes_a_newer_job_with_the_same_id() {
        let registry = CancelRegistry::default();
        let old = registry.register("job-1-6");
        let new = registry.register("job-1-6");
        drop(old);
        assert!(registry.contains("job-1-6"));
        assert!(registry.signal("job-1-6"));
        assert!(new.flag.load(Ordering::SeqCst));
    }
}
