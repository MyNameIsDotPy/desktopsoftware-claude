// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! IPC commands for Display colours (see docs/display-colours.md), and the
//! thread that keeps the grades on the screens.
//!
//! None of this needs administrator rights. Every change that stays is in the
//! audit log; the steps of a slider being moved are not.

use std::path::Path;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use core_color::{Engine, Grade, State, System};
use core_model::{AuditOutcome, Privilege};
use tauri::{AppHandle, Emitter, Manager};

use crate::audit::AuditService;
use crate::jobs;

/// Emitted when something other than the page changed what it shows.
const CHANGED_EVENT: &str = "displayColor://changed";

type Shared = Arc<Mutex<Engine<System>>>;

fn lock(engine: &Shared) -> MutexGuard<'_, Engine<System>> {
    engine.lock().unwrap_or_else(|held| held.into_inner())
}

pub struct ColorState {
    engine: Shared,
    /// Tells the watcher that what it waits for may have changed.
    wake: Sender<()>,
}

impl ColorState {
    /// Puts the kept grades on the screens and watches them. The thread sleeps
    /// without waking while there is no grade.
    pub fn start(app: &AppHandle, data: &Path) -> Self {
        let engine: Shared = Arc::new(Mutex::new(Engine::new(System, data.to_path_buf())));
        let (wake, woken) = channel();
        let (app, watched) = (app.clone(), engine.clone());
        std::thread::spawn(move || {
            lock(&watched).tick(Instant::now());
            loop {
                let wait = lock(&watched).next_wake(Instant::now());
                let waited = match wait {
                    None => woken.recv().map_err(|_| RecvTimeoutError::Disconnected),
                    Some(wait) => woken.recv_timeout(wait),
                };
                match waited {
                    Ok(()) => continue,
                    Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {}
                }
                let (news, gave_up) = {
                    let mut engine = lock(&watched);
                    let asking = engine.confirming();
                    let news = engine.tick(Instant::now());
                    (news, asking && !engine.confirming())
                };
                if gave_up {
                    record(
                        &app,
                        "display_color.revert",
                        "Put the colours back: nobody confirmed the change",
                        None,
                    );
                }
                if news {
                    let _ = app.emit(CHANGED_EVENT, ());
                }
            }
        });
        Self { engine, wake }
    }

    /// When the app ends: what was not kept does not stay, be it a change
    /// nobody confirmed or a slider still held. Does nothing otherwise.
    pub fn shutdown(&self) {
        lock(&self.engine).revert();
    }
}

fn record(app: &AppHandle, operation: &str, detail: &str, error: Option<&str>) {
    let audit = app.state::<AuditService>();
    audit.record(
        operation,
        "end",
        "user",
        Privilege::Standard,
        if error.is_none() {
            AuditOutcome::Success
        } else {
            AuditOutcome::Failure
        },
        audit.hash_path("display colours"),
        "low",
        error.map_or_else(|| detail.to_owned(), |error| format!("{detail}: {error}")),
    );
}

/// Runs work on the engine off the UI thread and wakes the watcher.
async fn run<T: Send + 'static>(
    app: AppHandle,
    work: impl FnOnce(&AppHandle, &mut Engine<System>) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    jobs::blocking(move || {
        let state = app.state::<ColorState>();
        let result = work(&app, &mut lock(&state.engine));
        let _ = state.wake.send(());
        result
    })
    .await
}

fn check(keys: &[String]) -> Result<(), String> {
    let fine =
        (1..=16).contains(&keys.len()) && keys.iter().all(|key| core_system::displays::is_key(key));
    fine.then_some(())
        .ok_or_else(|| "That is no monitor.".to_owned())
}

fn monitors(keys: &[String]) -> String {
    match keys.len() {
        1 => "1 monitor".to_owned(),
        count => format!("{count} monitors"),
    }
}

/// One change of the grades: done, recorded, and the new state.
async fn change(
    app: AppHandle,
    operation: &'static str,
    detail: String,
    work: impl FnOnce(&mut Engine<System>) -> Result<(), String> + Send + 'static,
) -> Result<State, String> {
    run(app, move |app, engine| {
        let result = work(engine);
        record(
            app,
            operation,
            &detail,
            result.as_ref().err().map(String::as_str),
        );
        result.map(|()| engine.state(Instant::now()))
    })
    .await
}

#[tauri::command]
pub async fn display_color_state(app: AppHandle) -> Result<State, String> {
    run(app, |_, engine| Ok(engine.state(Instant::now()))).await
}

/// Shows a grade while a slider moves, without keeping it.
#[tauri::command]
pub async fn display_color_preview(
    app: AppHandle,
    keys: Vec<String>,
    grade: Grade,
) -> Result<(), String> {
    check(&keys)?;
    run(app, move |_, engine| engine.preview(&keys, grade)).await
}

/// Takes a grade. A strong one has to be confirmed (see `state.confirm`).
#[tauri::command]
pub async fn display_color_commit(
    app: AppHandle,
    keys: Vec<String>,
    grade: Grade,
) -> Result<State, String> {
    check(&keys)?;
    let detail = format!("Changed the colours of {}", monitors(&keys));
    change(app, "display_color.apply", detail, move |engine| {
        engine.commit(&keys, grade, Instant::now()).map(|_| ())
    })
    .await
}

#[tauri::command]
pub async fn display_color_keep(app: AppHandle) -> Result<State, String> {
    let detail = "Kept the new colours".to_owned();
    change(app, "display_color.keep", detail, |engine| {
        engine.keep().map(|_| ())
    })
    .await
}

/// Back to what was kept: "go back", Esc, or a grade that was only tried.
#[tauri::command]
pub async fn display_color_revert(app: AppHandle) -> Result<State, String> {
    run(app, |app, engine| {
        let asking = engine.confirming();
        engine.revert();
        if asking {
            record(
                app,
                "display_color.revert",
                "Went back to the colours before",
                None,
            );
        }
        Ok(engine.state(Instant::now()))
    })
    .await
}

#[tauri::command]
pub async fn display_color_enable(
    app: AppHandle,
    keys: Vec<String>,
    on: bool,
) -> Result<State, String> {
    check(&keys)?;
    let what = if on { "on" } else { "off" };
    let detail = format!("Switched the colours of {} {what}", monitors(&keys));
    change(app, "display_color.enable", detail, move |engine| {
        engine.enable(&keys, on)
    })
    .await
}

#[tauri::command]
pub async fn display_color_reset(app: AppHandle, keys: Vec<String>) -> Result<State, String> {
    check(&keys)?;
    let detail = format!("Restored the original colours of {}", monitors(&keys));
    change(app, "display_color.reset", detail, move |engine| {
        engine.reset(&keys)
    })
    .await
}

#[tauri::command]
pub async fn display_color_preset_save(
    app: AppHandle,
    name: String,
    grade: Grade,
) -> Result<State, String> {
    run(app, move |_, engine| {
        engine.save_preset(&name, grade)?;
        Ok(engine.state(Instant::now()))
    })
    .await
}

#[tauri::command]
pub async fn display_color_preset_rename(
    app: AppHandle,
    from: String,
    to: String,
) -> Result<State, String> {
    run(app, move |_, engine| {
        engine.rename_preset(&from, &to)?;
        Ok(engine.state(Instant::now()))
    })
    .await
}

#[tauri::command]
pub async fn display_color_preset_delete(app: AppHandle, name: String) -> Result<State, String> {
    run(app, move |_, engine| {
        engine.delete_preset(&name)?;
        Ok(engine.state(Instant::now()))
    })
    .await
}
