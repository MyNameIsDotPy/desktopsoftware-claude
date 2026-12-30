// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Change tools: `files_move`, `files_mkdir`, `files_rename`,
//! `files_recycle`.
//!
//! **Planning never changes anything** (ADR-003). It checks every path with
//! the policy, looks at the disk (existence, attributes, free names) and
//! returns a [`PlanDraft`] whose steps the handlers in
//! [`steps`](super::steps) run after the user allows the plan.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    Attrs, Env, MAX_STEPS, count, drive_of, free_name, is_within, key, meta, name_of, parse,
    same_path, spec,
};
use crate::error::ToolError;
use crate::fingerprint::Fingerprint;
use crate::plan::{PlanDraft, Step, Undoable};
use crate::tool::{Risk, Tier, Tool, ToolCtx, ToolOutcome, ToolSpec};

/// Step kinds of this module.
pub mod kinds {
    /// Move a file or folder: `{ from, to, isDir }`.
    pub const MOVE: &str = "files.move";
    /// Create one folder: `{ path }`.
    pub const MKDIR: &str = "files.mkdir";
    /// Rename in place: `{ from, to, newName }`.
    pub const RENAME: &str = "files.rename";
    /// Send to the Recycle Bin: `{ path }`.
    pub const RECYCLE: &str = "files.recycle";
}

/// The Change tools of this module (without `files_sort`).
pub(super) fn tools(env: &Env) -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(MoveTool::new(env.clone())),
        Arc::new(MkdirTool::new(env.clone())),
        Arc::new(RenameTool::new()),
        Arc::new(RecycleTool::new()),
    ]
}

/// The most entries a folder may have to be moved or recycled as a whole
/// (they are all checked against the policy first). Issue #52: a project
/// folder with its `node_modules` or `target` easily passes 10,000.
pub(super) const MAX_FOLDER_ENTRIES: usize = 100_000;

/// Walks every entry under `dir` (links are not followed: a link is not a
/// folder here) and calls `visit` with each entry and its path. `visit`
/// returns the path to descend into for a folder, or `None`. Stops with a
/// readable error past `limit` entries, and honours the cancel flag on
/// every entry, so a large folder doesn't hold up a cancelled run.
pub(super) fn walk_folder(
    ctx: &ToolCtx,
    dir: &Path,
    limit: usize,
    smaller: &str,
    mut visit: impl FnMut(&std::fs::DirEntry, PathBuf) -> Result<Option<PathBuf>, ToolError>,
) -> Result<(), ToolError> {
    let mut stack = vec![dir.to_path_buf()];
    let mut seen = 0usize;
    while let Some(current) = stack.pop() {
        ctx.check_cancelled()?;
        let read = std::fs::read_dir(&current).map_err(|err| ToolError::io(&current, &err))?;
        for item in read {
            ctx.check_cancelled()?;
            let item = item.map_err(|err| ToolError::io(&current, &err))?;
            seen += 1;
            if seen > limit {
                return Err(ToolError::Failed(format!(
                    "{} holds more than {} items, too many to check; {smaller}",
                    dir.display(),
                    thousands(limit)
                )));
            }
            let path = item.path();
            if let Some(next) = visit(&item, path)? {
                stack.push(next);
            }
        }
    }
    Ok(())
}

/// `100000` as `100,000`, for the refusal sentence.
pub(super) fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Refuses a folder that holds anything agents may not change (secrets,
/// git internals, links): recycling it would take those along.
pub(super) fn check_folder_contents(ctx: &ToolCtx, dir: &Path) -> Result<(), ToolError> {
    check_folder_contents_within(ctx, dir, MAX_FOLDER_ENTRIES)
}

/// [`check_folder_contents`] with a given entry limit (tests use a small one).
pub(super) fn check_folder_contents_within(
    ctx: &ToolCtx,
    dir: &Path,
    limit: usize,
) -> Result<(), ToolError> {
    walk_folder(
        ctx,
        dir,
        limit,
        "move or recycle smaller parts of it.",
        |item, path| {
            let path = ctx.check_write(&path).map_err(|err| {
                ToolError::Failed(format!(
                    "{} can't be changed as a whole because of something inside it: {err}",
                    dir.display()
                ))
            })?;
            Ok(item.file_type().is_ok_and(|t| t.is_dir()).then_some(path))
        },
    )
}

/// Checks a folder before it is moved or renamed as a whole (ADR-008,
/// "Moving whole folders"): git internals, `.env*` files and links may go
/// along; any other always-denied location inside (`.ssh`, `AppData`,
/// `.claude`, browser profiles, `*.kdbx`...) refuses the move. Only the
/// names are listed: no file is opened, links are not followed, and
/// nothing inside is read.
pub(super) fn check_folder_movable(ctx: &ToolCtx, dir: &Path) -> Result<(), ToolError> {
    check_folder_movable_within(ctx, dir, MAX_FOLDER_ENTRIES)
}

/// [`check_folder_movable`] with a given entry limit (tests use a small one).
pub(super) fn check_folder_movable_within(
    ctx: &ToolCtx,
    dir: &Path,
    limit: usize,
) -> Result<(), ToolError> {
    walk_folder(
        ctx,
        dir,
        limit,
        "move smaller parts of it.",
        |item, path| {
            if let Some(reason) = ctx.policy.carry_denied(&path) {
                return Err(ToolError::Failed(format!(
                    "{} can't be moved as a whole because {} is inside it: {reason}.",
                    dir.display(),
                    path.display()
                )));
            }
            // From the directory listing. A symlink or junction is not a
            // folder here: it moves as it is, and what it points to is
            // never looked at.
            let file_type = item.file_type().map_err(|err| ToolError::io(&path, &err))?;
            Ok(file_type.is_dir().then_some(path))
        },
    )
}

/// Whether new items in `dir` would be inside a cloud folder: the nearest
/// folder that exists is a cloud placeholder.
fn lands_in_cloud(attrs: &Attrs, dir: &Path) -> bool {
    dir.ancestors()
        .find_map(|ancestor| attrs.info(ancestor).ok().flatten())
        .is_some_and(|info| info.is_cloud())
}

/// Refuses moving a OneDrive item out of OneDrive: Windows would download
/// it first, and agents never download (ADR-008, "OneDrive boundary").
///
/// `onedrive` holds the registered OneDrive folders. An item under one of
/// them may only move to a place under the same one. When none is
/// registered, or for a cloud placeholder outside all of them (another
/// cloud provider), the older test applies: a cloud item may only move to
/// where the nearest existing folder is a cloud folder too.
pub(super) fn check_cloud_move(
    attrs: &Attrs,
    onedrive: &[PathBuf],
    from: &Path,
    to_dir: &Path,
) -> Result<(), ToolError> {
    if let Some(home) = super::onedrive::home_of(onedrive, from) {
        if is_within(to_dir, home) {
            return Ok(());
        }
        return Err(ToolError::Failed(format!(
            "{} is in OneDrive ({}); moving it out of OneDrive would download it, and agents \
             never download files.",
            from.display(),
            home.display()
        )));
    }
    let from_cloud = attrs
        .info(from)
        .ok()
        .flatten()
        .is_some_and(|i| i.is_cloud());
    if from_cloud && !lands_in_cloud(attrs, to_dir) {
        return Err(ToolError::Failed(format!(
            "{} is a OneDrive item; moving it out of OneDrive would download it, and agents \
             never download files.",
            from.display()
        )));
    }
    Ok(())
}

/// Refuses a move between drives (it would be a copy and a delete).
pub(super) fn check_same_drive(from: &Path, to: &Path) -> Result<(), ToolError> {
    if drive_of(from) != drive_of(to) {
        return Err(ToolError::Failed(format!(
            "{} and {} are on different drives; agents only move within one drive, so nothing \
             is copied or deleted.",
            from.display(),
            to.display()
        )));
    }
    Ok(())
}

/// Builds the steps of one plan.
pub(super) struct Planner<'a> {
    ctx: &'a ToolCtx,
    env: &'a Env,
    /// The registered OneDrive folders, read once per plan.
    onedrive: Vec<PathBuf>,
    steps: Vec<Step>,
    fingerprints: Vec<Fingerprint>,
    /// Destinations claimed by earlier steps (lower-case keys).
    claimed: HashSet<String>,
    /// Sources already used.
    sources: HashSet<String>,
    /// Folders a step will create.
    created: HashSet<String>,
    moved_files: usize,
    moved_folders: usize,
}

impl<'a> Planner<'a> {
    pub(super) fn new(ctx: &'a ToolCtx, env: &'a Env) -> Self {
        Self {
            ctx,
            env,
            onedrive: env.onedrive.user_folders(),
            steps: Vec::new(),
            fingerprints: Vec::new(),
            claimed: HashSet::new(),
            sources: HashSet::new(),
            created: HashSet::new(),
            moved_files: 0,
            moved_folders: 0,
        }
    }

    fn push(
        &mut self,
        kind: &str,
        params: Value,
        describe: String,
        risk: Risk,
        undoable: bool,
    ) -> Result<(), ToolError> {
        if self.steps.len() >= MAX_STEPS {
            return Err(ToolError::Failed(format!(
                "This would need more than {MAX_STEPS} steps, more than one plan may have. \
                 Narrow it down, for example one folder at a time."
            )));
        }
        self.steps.push(Step {
            index: u32::try_from(self.steps.len()).unwrap_or(u32::MAX),
            kind: kind.to_string(),
            params,
            describe,
            risk,
            undoable,
        });
        Ok(())
    }

    /// Number of steps so far.
    pub(super) fn len(&self) -> usize {
        self.steps.len()
    }

    /// Folders the plan creates.
    pub(super) fn created_count(&self) -> usize {
        self.created.len()
    }

    /// Whether `dir` exists now or a step creates it.
    fn dir_available(&self, dir: &Path) -> Result<bool, ToolError> {
        if self.created.contains(&key(dir)) {
            return Ok(true);
        }
        match meta(dir)? {
            Some(meta) if meta.is_dir() => Ok(true),
            Some(_) => Err(ToolError::InvalidArgs(format!(
                "{} is a file, not a folder.",
                dir.display()
            ))),
            None => Ok(false),
        }
    }

    /// Adds `files.mkdir` steps for `dir` and every missing folder above
    /// it, outermost first. Nothing for folders that exist.
    pub(super) fn mkdir_all(&mut self, dir: &Path) -> Result<(), ToolError> {
        let dir = self.ctx.check_write(dir)?;
        let mut missing = Vec::new();
        let mut current = Some(dir.as_path());
        while let Some(path) = current {
            if self.dir_available(path)? {
                break;
            }
            missing.push(path.to_path_buf());
            current = path.parent();
        }
        for path in missing.into_iter().rev() {
            let path = self.ctx.check_write(&path)?;
            if self.claimed.contains(&key(&path)) {
                return Err(ToolError::InvalidArgs(format!(
                    "{} is used twice in this plan.",
                    path.display()
                )));
            }
            self.created.insert(key(&path));
            self.claimed.insert(key(&path));
            self.push(
                kinds::MKDIR,
                json!({ "path": path }),
                format!("Create the folder {}", path.display()),
                Risk::Medium,
                true,
            )?;
        }
        Ok(())
    }

    /// Checks a source for moving or renaming; returns (path, is_dir).
    fn source(&mut self, from: &Path) -> Result<(PathBuf, bool), ToolError> {
        let from = self.ctx.check_write(from)?;
        let Some(meta) = meta(&from)? else {
            return Err(ToolError::NotFound(from.display().to_string()));
        };
        if !self.sources.insert(key(&from)) {
            return Err(ToolError::InvalidArgs(format!(
                "{} is listed more than once.",
                from.display()
            )));
        }
        if meta.is_dir() {
            check_folder_movable(self.ctx, &from)?;
        }
        Ok((from, meta.is_dir()))
    }

    /// Adds a `files.move` step of `from` into `to_dir` under `name`, or a
    /// free variant of it (`name (2).ext`). Returns the destination.
    pub(super) fn move_into(
        &mut self,
        from: &Path,
        to_dir: &Path,
        name: &str,
    ) -> Result<PathBuf, ToolError> {
        let (from, is_dir) = self.source(from)?;
        let to_dir = self.ctx.check_read(to_dir)?;
        if !self.dir_available(&to_dir)? {
            return Err(ToolError::NotFound(format!(
                "The folder {}",
                to_dir.display()
            )));
        }
        let wanted = self.ctx.check_write(&to_dir.join(name))?;
        if same_path(&wanted, &from) {
            return Err(ToolError::InvalidArgs(format!(
                "{} is already there.",
                from.display()
            )));
        }
        if is_dir && is_within(&wanted, &from) {
            return Err(ToolError::InvalidArgs(format!(
                "{} can't be moved into itself.",
                from.display()
            )));
        }
        check_same_drive(&from, &wanted)?;
        check_cloud_move(&self.env.attrs, &self.onedrive, &from, &to_dir)?;
        let to = self.ctx.check_write(&free_name(&wanted, &self.claimed)?)?;
        self.claimed.insert(key(&to));
        self.fingerprints.push(Fingerprint::take(&from)?);
        let renamed = if same_path(&to, &wanted) {
            String::new()
        } else {
            format!(" (as {}, the name was taken)", name_of(&to))
        };
        self.push(
            kinds::MOVE,
            json!({ "from": from, "to": to, "isDir": is_dir }),
            format!("Move {} to {}{renamed}", from.display(), to_dir.display()),
            Risk::Medium,
            true,
        )?;
        if is_dir {
            self.moved_folders += 1;
        } else {
            self.moved_files += 1;
        }
        Ok(to)
    }

    /// "3 files and 1 folder".
    pub(super) fn moved_text(&self) -> String {
        match (self.moved_files, self.moved_folders) {
            (files, 0) => count(files, "file", "files"),
            (0, folders) => count(folders, "folder", "folders"),
            (files, folders) => format!(
                "{} and {}",
                count(files, "file", "files"),
                count(folders, "folder", "folders")
            ),
        }
    }

    /// The draft; `undoable` from the steps.
    pub(super) fn finish(self, summary: String) -> Result<ToolOutcome, ToolError> {
        if self.steps.is_empty() {
            return Err(ToolError::Failed("There is nothing to do.".into()));
        }
        Ok(ToolOutcome::Plan(PlanDraft {
            summary,
            undoable: Undoable::from_steps(&self.steps),
            steps: self.steps,
            fingerprints: self.fingerprints,
            needs_admin: false,
        }))
    }
}

/// "Downloads" when every path is in one folder, else "3 folders".
fn from_text(paths: &[PathBuf]) -> String {
    let parents: HashSet<String> = paths.iter().filter_map(|p| p.parent()).map(key).collect();
    match (parents.len(), paths.first().and_then(|p| p.parent())) {
        (1, Some(parent)) => name_of(parent),
        (n, _) => count(n, "folder", "folders"),
    }
}

// ---------------------------------------------------------------- files_move

/// `files_move`: move or rename many items; never overwrites.
pub struct MoveTool {
    spec: ToolSpec,
    env: Env,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MoveItem {
    from: PathBuf,
    to: Option<PathBuf>,
    to_folder: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MoveArgs {
    items: Vec<MoveItem>,
}

impl MoveTool {
    pub(super) fn new(env: Env) -> Self {
        let spec = spec(
            "files_move",
            "Move files and folders",
            "Plan moving files and folders, each to a full new path (`to`) or into a folder \
             (`toFolder`). Nothing is overwritten: a taken name gets a free one such as \
             'name (2).ext'. Moves stay on one drive. Needs the user's approval; undoable.",
            Tier::Change,
            json!({
                "type": "object",
                "properties": {
                    "items": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": MAX_STEPS,
                        "items": {
                            "type": "object",
                            "properties": {
                                "from": { "type": "string" },
                                "to": { "type": "string" },
                                "toFolder": { "type": "string" }
                            },
                            "required": ["from"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["items"],
                "additionalProperties": false
            }),
        );
        Self { spec, env }
    }
}

impl Tool for MoveTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: Value) -> Result<ToolOutcome, ToolError> {
        let args: MoveArgs = parse(args)?;
        if args.items.is_empty() {
            return Err(ToolError::InvalidArgs("items may not be empty.".into()));
        }
        let mut planner = Planner::new(ctx, &self.env);
        let mut sources = Vec::new();
        let mut folders = HashSet::new();
        for item in &args.items {
            ctx.check_cancelled()?;
            let (dir, name) = match (&item.to, &item.to_folder) {
                (Some(to), None) => {
                    let name = to.file_name().ok_or_else(|| {
                        ToolError::InvalidArgs(format!("{} has no file name.", to.display()))
                    })?;
                    let parent = to.parent().ok_or_else(|| {
                        ToolError::InvalidArgs(format!("{} has no folder.", to.display()))
                    })?;
                    (parent.to_path_buf(), name.to_string_lossy().to_string())
                }
                (None, Some(folder)) => (folder.clone(), name_of(&item.from)),
                _ => {
                    return Err(ToolError::InvalidArgs(format!(
                        "Give either `to` or `toFolder` for {}.",
                        item.from.display()
                    )));
                }
            };
            core_files::shell::validate_name(&name).map_err(ToolError::InvalidArgs)?;
            planner.move_into(&item.from, &dir, &name)?;
            sources.push(item.from.clone());
            folders.insert(key(&dir));
        }
        let summary = format!(
            "Move {} from {} into {}",
            planner.moved_text(),
            from_text(&sources),
            count(folders.len(), "folder", "folders")
        );
        planner.finish(summary)
    }
}

// --------------------------------------------------------------- files_mkdir

/// `files_mkdir`: create folders.
pub struct MkdirTool {
    spec: ToolSpec,
    env: Env,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MkdirArgs {
    paths: Vec<PathBuf>,
}

impl MkdirTool {
    pub(super) fn new(env: Env) -> Self {
        let spec = spec(
            "files_mkdir",
            "Create folders",
            "Plan creating folders (and any missing folders above them). Needs the user's \
             approval; undo removes a created folder only while it is empty.",
            Tier::Change,
            json!({
                "type": "object",
                "properties": {
                    "paths": { "type": "array", "minItems": 1, "items": { "type": "string" } }
                },
                "required": ["paths"],
                "additionalProperties": false
            }),
        );
        Self { spec, env }
    }
}

impl Tool for MkdirTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: Value) -> Result<ToolOutcome, ToolError> {
        let args: MkdirArgs = parse(args)?;
        let mut planner = Planner::new(ctx, &self.env);
        for path in &args.paths {
            ctx.check_cancelled()?;
            let checked = ctx.check_write(path)?;
            if let Some(name) = checked.file_name() {
                core_files::shell::validate_name(&name.to_string_lossy())
                    .map_err(ToolError::InvalidArgs)?;
            }
            if meta(&checked)?.is_some() {
                return Err(ToolError::InvalidArgs(format!(
                    "{} already exists.",
                    checked.display()
                )));
            }
            planner.mkdir_all(&checked)?;
        }
        let summary = format!(
            "Create {} in {}",
            count(planner.created_count(), "folder", "folders"),
            from_text(&args.paths)
        );
        planner.finish(summary)
    }
}

// -------------------------------------------------------------- files_rename

/// `files_rename`: rename one item in place.
pub struct RenameTool {
    spec: ToolSpec,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RenameArgs {
    path: PathBuf,
    new_name: String,
}

impl RenameTool {
    pub(super) fn new() -> Self {
        let spec = spec(
            "files_rename",
            "Rename a file or folder",
            "Plan renaming a file or folder in its own folder. Refused if the new name is taken \
             or not a valid Windows name. Needs the user's approval; undoable.",
            Tier::Change,
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "newName": { "type": "string", "minLength": 1 }
                },
                "required": ["path", "newName"],
                "additionalProperties": false
            }),
        );
        Self { spec }
    }
}

/// Plans one rename: (from, to, is_dir).
pub(super) fn plan_rename(
    ctx: &ToolCtx,
    from: &Path,
    new_name: &str,
) -> Result<(PathBuf, PathBuf, bool), ToolError> {
    core_files::shell::validate_name(new_name).map_err(ToolError::InvalidArgs)?;
    let from = ctx.check_write(from)?;
    let Some(meta) = meta(&from)? else {
        return Err(ToolError::NotFound(from.display().to_string()));
    };
    let parent = from
        .parent()
        .ok_or_else(|| ToolError::InvalidArgs(format!("{} can't be renamed.", from.display())))?;
    let to = ctx.check_write(&parent.join(new_name.trim()))?;
    if to.as_os_str() == from.as_os_str() {
        return Err(ToolError::InvalidArgs(format!(
            "{} already has that name.",
            from.display()
        )));
    }
    // A change of case only is the same item; anything else must be free.
    if !same_path(&to, &from) && super::meta(&to)?.is_some() {
        return Err(ToolError::Failed(format!(
            "Something named {} already exists in {}.",
            name_of(&to),
            parent.display()
        )));
    }
    if meta.is_dir() {
        check_folder_movable(ctx, &from)?;
    }
    Ok((from, to, meta.is_dir()))
}

impl Tool for RenameTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: Value) -> Result<ToolOutcome, ToolError> {
        let args: RenameArgs = parse(args)?;
        let (from, to, _) = plan_rename(ctx, &args.path, &args.new_name)?;
        // A rename stays in the same folder, so it never leaves OneDrive.
        let describe = format!("Rename {} to {}", from.display(), name_of(&to));
        let step = Step {
            index: 0,
            kind: kinds::RENAME.to_string(),
            params: json!({ "from": from, "to": to, "newName": name_of(&to) }),
            describe: describe.clone(),
            risk: Risk::Medium,
            undoable: true,
        };
        Ok(ToolOutcome::Plan(PlanDraft {
            summary: format!("Rename {} to {}", name_of(&from), name_of(&to)),
            fingerprints: vec![Fingerprint::take(&from)?],
            steps: vec![step],
            needs_admin: false,
            undoable: Undoable::Yes,
        }))
    }
}

// ------------------------------------------------------------- files_recycle

/// `files_recycle`: send items to the Recycle Bin.
pub struct RecycleTool {
    spec: ToolSpec,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecycleArgs {
    paths: Vec<PathBuf>,
}

impl RecycleTool {
    pub(super) fn new() -> Self {
        let spec = spec(
            "files_recycle",
            "Send to the Recycle Bin",
            "Plan sending files and folders to the Recycle Bin (never deleted for good: refused \
             where Windows has no Recycle Bin). Needs the user's approval; restore from the \
             Recycle Bin to undo.",
            Tier::Change,
            json!({
                "type": "object",
                "properties": {
                    "paths": { "type": "array", "minItems": 1, "items": { "type": "string" } }
                },
                "required": ["paths"],
                "additionalProperties": false
            }),
        );
        Self { spec }
    }
}

impl Tool for RecycleTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: Value) -> Result<ToolOutcome, ToolError> {
        let args: RecycleArgs = parse(args)?;
        if args.paths.is_empty() {
            return Err(ToolError::InvalidArgs("paths may not be empty.".into()));
        }
        let mut steps = Vec::new();
        let mut fingerprints = Vec::new();
        let mut seen = HashSet::new();
        let (mut files, mut folders) = (0, 0);
        for path in &args.paths {
            ctx.check_cancelled()?;
            let path = ctx.check_write(path)?;
            if !seen.insert(key(&path)) {
                return Err(ToolError::InvalidArgs(format!(
                    "{} is listed more than once.",
                    path.display()
                )));
            }
            let Some(meta) = meta(&path)? else {
                return Err(ToolError::NotFound(path.display().to_string()));
            };
            if meta.is_dir() {
                check_folder_contents(ctx, &path)?;
                folders += 1;
            } else {
                files += 1;
            }
            if steps.len() >= MAX_STEPS {
                return Err(ToolError::Failed(format!(
                    "More than {MAX_STEPS} items; recycle them in smaller groups."
                )));
            }
            fingerprints.push(Fingerprint::take(&path)?);
            steps.push(Step {
                index: u32::try_from(steps.len()).unwrap_or(u32::MAX),
                kind: kinds::RECYCLE.to_string(),
                params: json!({ "path": path }),
                describe: format!(
                    "Send {} to the Recycle Bin (to undo, restore it from the Recycle Bin)",
                    path.display()
                ),
                // Not undoable by the app: shown as risky.
                risk: Risk::High,
                undoable: false,
            });
        }
        let what = match (files, folders) {
            (f, 0) => count(f, "file", "files"),
            (0, d) => count(d, "folder", "folders"),
            (f, d) => format!(
                "{} and {}",
                count(f, "file", "files"),
                count(d, "folder", "folders")
            ),
        };
        Ok(ToolOutcome::Plan(PlanDraft {
            summary: format!("Send {what} to the Recycle Bin"),
            steps,
            fingerprints,
            needs_admin: false,
            undoable: Undoable::No,
        }))
    }
}
