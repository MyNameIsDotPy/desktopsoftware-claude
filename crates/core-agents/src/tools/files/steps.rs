// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Step handlers: they run and undo the steps of an approved plan.
//!
//! Each run and undo checks its paths with the policy again (it may have
//! changed since planning) and checks the disk again: a move refuses if
//! anything is at the destination, an undo refuses if the item is no longer
//! as the step left it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::plan::{
    check_cloud_move, check_folder_contents, check_folder_movable, check_same_drive, kinds,
};
use super::{Env, meta, name_of, os, same_path};
use crate::error::ToolError;
use crate::fingerprint::Fingerprint;
use crate::plan::Step;
use crate::step::StepHandler;
use crate::tool::ToolCtx;

/// The step handlers of this module.
pub(super) fn handlers(env: &Env) -> Vec<Arc<dyn StepHandler>> {
    vec![
        Arc::new(MoveHandler { env: env.clone() }),
        Arc::new(MkdirHandler),
        Arc::new(RenameHandler),
        Arc::new(RecycleHandler),
    ]
}

fn params<T: for<'de> Deserialize<'de>>(step: &Step) -> Result<T, ToolError> {
    serde_json::from_value(step.params.clone()).map_err(|err| {
        ToolError::InvalidArgs(format!("step {} has invalid parameters: {err}", step.index))
    })
}

/// What a move or rename leaves in the journal, to undo it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveJournal {
    /// Where the item was.
    pub from: PathBuf,
    /// Where it is now.
    pub to: PathBuf,
    /// The item at `to` right after the move.
    pub after: Fingerprint,
}

fn same_state(a: &Fingerprint, b: &Fingerprint) -> bool {
    a.exists == b.exists
        && a.is_dir == b.is_dir
        && a.size == b.size
        && a.modified_ms == b.modified_ms
}

/// Moves `from` to `to` after checking everything again.
fn run_move(ctx: &ToolCtx, env: Option<&Env>, from: &Path, to: &Path) -> Result<Value, ToolError> {
    ctx.check_cancelled()?;
    let from = ctx.check_write(from)?;
    let to = ctx.check_write(to)?;
    let Some(source) = meta(&from)? else {
        return Err(ToolError::Failed(format!(
            "{} is no longer there.",
            from.display()
        )));
    };
    if !same_path(&from, &to) && meta(&to)?.is_some() {
        return Err(ToolError::Failed(format!(
            "Something is already at {}; nothing was overwritten.",
            to.display()
        )));
    }
    check_same_drive(&from, &to)?;
    if let (Some(env), Some(parent)) = (env, to.parent()) {
        check_cloud_move(&env.attrs, &env.onedrive.user_folders(), &from, parent)?;
    }
    if source.is_dir() {
        check_folder_movable(ctx, &from)?;
    }
    os::move_no_replace(&from, &to)?;
    let after = Fingerprint::take(&to)?;
    serde_json::to_value(MoveJournal { from, to, after })
        .map_err(|err| ToolError::Failed(err.to_string()))
}

/// Moves an item back where it was, if it is still as the move left it.
fn undo_move(ctx: &ToolCtx, journal: &Value) -> Result<(), ToolError> {
    let journal: MoveJournal = serde_json::from_value(journal.clone())
        .map_err(|err| ToolError::Failed(format!("The undo record is not valid: {err}.")))?;
    let from = ctx.check_write(&journal.from)?;
    let to = ctx.check_write(&journal.to)?;
    let now = Fingerprint::take(&to)?;
    if !now.exists {
        return Err(ToolError::Failed(format!(
            "{} is no longer there, so it was not moved back.",
            to.display()
        )));
    }
    if !same_state(&now, &journal.after) {
        return Err(ToolError::Failed(format!(
            "{} has changed since it was moved, so it was left where it is.",
            to.display()
        )));
    }
    if !same_path(&from, &to) && meta(&from)?.is_some() {
        return Err(ToolError::Failed(format!(
            "Something new is at {}, so {} was not moved back.",
            from.display(),
            name_of(&to)
        )));
    }
    if let Some(parent) = from.parent()
        && !meta(parent)?.is_some_and(|m| m.is_dir())
    {
        return Err(ToolError::Failed(format!(
            "The folder {} no longer exists, so {} was not moved back.",
            parent.display(),
            name_of(&to)
        )));
    }
    // Something denied may have been put inside the folder since.
    if now.is_dir {
        check_folder_movable(ctx, &to)?;
    }
    os::move_no_replace(&to, &from)
}

/// Runs `files.move` steps.
pub struct MoveHandler {
    env: Env,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MoveParams {
    from: PathBuf,
    to: PathBuf,
}

impl StepHandler for MoveHandler {
    fn kind(&self) -> &'static str {
        kinds::MOVE
    }

    fn needs_admin(&self, _step: &Step) -> bool {
        false
    }

    fn run(&self, ctx: &ToolCtx, step: &Step) -> Result<Value, ToolError> {
        let p: MoveParams = params(step)?;
        run_move(ctx, Some(&self.env), &p.from, &p.to)
    }

    fn undo(&self, ctx: &ToolCtx, _step: &Step, journal: &Value) -> Result<(), ToolError> {
        undo_move(ctx, journal)
    }
}

/// Runs `files.rename` steps.
pub struct RenameHandler;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RenameParams {
    from: PathBuf,
    to: PathBuf,
    new_name: String,
}

impl StepHandler for RenameHandler {
    fn kind(&self) -> &'static str {
        kinds::RENAME
    }

    fn needs_admin(&self, _step: &Step) -> bool {
        false
    }

    fn run(&self, ctx: &ToolCtx, step: &Step) -> Result<Value, ToolError> {
        let p: RenameParams = params(step)?;
        core_files::shell::validate_name(&p.new_name).map_err(ToolError::InvalidArgs)?;
        let same_folder = p
            .from
            .parent()
            .zip(p.to.parent())
            .is_some_and(|(a, b)| same_path(a, b));
        if !same_folder || name_of(&p.to) != p.new_name {
            return Err(ToolError::InvalidArgs(format!(
                "step {} renames into another folder.",
                step.index
            )));
        }
        run_move(ctx, None, &p.from, &p.to)
    }

    fn undo(&self, ctx: &ToolCtx, _step: &Step, journal: &Value) -> Result<(), ToolError> {
        undo_move(ctx, journal)
    }
}

/// Runs `files.mkdir` steps.
pub struct MkdirHandler;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PathParams {
    path: PathBuf,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MkdirJournal {
    path: PathBuf,
    created: bool,
}

impl StepHandler for MkdirHandler {
    fn kind(&self) -> &'static str {
        kinds::MKDIR
    }

    fn needs_admin(&self, _step: &Step) -> bool {
        false
    }

    fn run(&self, ctx: &ToolCtx, step: &Step) -> Result<Value, ToolError> {
        ctx.check_cancelled()?;
        let p: PathParams = params(step)?;
        let path = ctx.check_write(&p.path)?;
        match meta(&path)? {
            // Made in the meantime (by the user or an earlier step): nothing
            // to do, and nothing to undo.
            Some(m) if m.is_dir() => return Ok(json!({ "path": path, "created": false })),
            Some(_) => {
                return Err(ToolError::Failed(format!(
                    "A file is already at {}, so the folder was not created.",
                    path.display()
                )));
            }
            None => {}
        }
        std::fs::create_dir(&path).map_err(|err| ToolError::io(&path, &err))?;
        Ok(json!({ "path": path, "created": true }))
    }

    fn undo(&self, ctx: &ToolCtx, _step: &Step, journal: &Value) -> Result<(), ToolError> {
        let journal: MkdirJournal = serde_json::from_value(journal.clone())
            .map_err(|err| ToolError::Failed(format!("The undo record is not valid: {err}.")))?;
        if !journal.created {
            return Ok(());
        }
        let path = ctx.check_write(&journal.path)?;
        match meta(&path)? {
            None => return Ok(()),
            Some(m) if !m.is_dir() => {
                return Err(ToolError::Failed(format!(
                    "{} is no longer a folder, so it was left alone.",
                    path.display()
                )));
            }
            Some(_) => {}
        }
        let empty = std::fs::read_dir(&path)
            .map_err(|err| ToolError::io(&path, &err))?
            .next()
            .is_none();
        if !empty {
            return Err(ToolError::Failed(format!(
                "{} is not empty any more, so it was kept.",
                path.display()
            )));
        }
        std::fs::remove_dir(&path).map_err(|err| ToolError::io(&path, &err))
    }
}

/// Runs `files.recycle` steps.
pub struct RecycleHandler;

impl StepHandler for RecycleHandler {
    fn kind(&self) -> &'static str {
        kinds::RECYCLE
    }

    fn needs_admin(&self, _step: &Step) -> bool {
        false
    }

    fn run(&self, ctx: &ToolCtx, step: &Step) -> Result<Value, ToolError> {
        ctx.check_cancelled()?;
        let p: PathParams = params(step)?;
        let path = ctx.check_write(&p.path)?;
        let Some(m) = meta(&path)? else {
            return Err(ToolError::Failed(format!(
                "{} is no longer there.",
                path.display()
            )));
        };
        if m.is_dir() {
            check_folder_contents(ctx, &path)?;
        }
        core_files::delete_to_recycle_bin(&path).map_err(|err| {
            ToolError::Failed(format!(
                "{} was not sent to the Recycle Bin: {err}",
                path.display()
            ))
        })?;
        Ok(json!({ "path": path }))
    }

    fn undo(&self, _ctx: &ToolCtx, _step: &Step, journal: &Value) -> Result<(), ToolError> {
        let what = journal
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or("The item");
        Err(ToolError::Failed(format!(
            "{what} is in the Recycle Bin; restore it from there."
        )))
    }
}
