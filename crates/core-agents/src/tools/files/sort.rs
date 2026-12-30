// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! `files_sort`: plan moving the files of a folder into subfolders by a
//! rule. The plan is `files.mkdir` steps for missing destination folders,
//! then `files.move` steps. Planning changes nothing.
//!
//! Rules: `byType` (Images, Videos, Documents...), `byDate` (`YYYY\MM` or
//! `YYYY` from the modified time, local time), `byExtension` (a map from
//! extension to folder name; other files stay). Only files are moved, never
//! folders. Files already in their place are left alone, and the
//! destination folders are never walked into, so nothing is moved into
//! itself. Entries the policy refuses are skipped and counted.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};

use super::plan::Planner;
use super::{Env, count, is_within, key, meta, name_of, os, parse, same_path, spec, walk};
use crate::error::ToolError;
use crate::tool::{Tier, Tool, ToolCtx, ToolOutcome, ToolResult, ToolSpec};

/// How to sort.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum Rule {
    /// By file category: Images, Videos, Music, Documents...
    ByType,
    /// By modified date.
    ByDate {
        /// `month` (`YYYY\MM`, the default) or `year` (`YYYY`).
        #[serde(default)]
        granularity: Granularity,
    },
    /// By extension: `{ "pdf": "PDFs", "jpg": "Photos" }`; other files stay.
    ByExtension {
        /// Extension (without the dot, any case) to folder name.
        map: BTreeMap<String, String>,
    },
}

/// Folder depth for [`Rule::ByDate`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Granularity {
    /// `YYYY\MM`.
    #[default]
    Month,
    /// `YYYY`.
    Year,
}

/// The folder names [`Rule::ByType`] uses.
fn type_folder(path: &Path) -> &'static str {
    use core_files::analyze::FileCategory as C;
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match C::for_extension(&ext) {
        C::Video => "Videos",
        C::Images => "Images",
        C::Audio => "Music",
        C::Documents => "Documents",
        C::Archives => "Archives",
        C::Code => "Code",
        C::Programs => "Programs",
        C::DiskImages => "Disk images",
        C::System => "Logs and data",
        C::Other => "Other",
    }
}

const TYPE_FOLDERS: &[&str] = &[
    "Videos",
    "Images",
    "Music",
    "Documents",
    "Archives",
    "Code",
    "Programs",
    "Disk images",
    "Logs and data",
    "Other",
];

impl Rule {
    /// The destination folder of a file, relative to the target, or `None`
    /// to leave it.
    fn bucket(&self, path: &Path, modified_ms: Option<i64>) -> Option<PathBuf> {
        match self {
            Rule::ByType => Some(PathBuf::from(type_folder(path))),
            Rule::ByDate { granularity } => {
                let (year, month) = os::local_year_month(modified_ms?)?;
                Some(match granularity {
                    Granularity::Month => {
                        PathBuf::from(format!("{year:04}")).join(format!("{month:02}"))
                    }
                    Granularity::Year => PathBuf::from(format!("{year:04}")),
                })
            }
            Rule::ByExtension { map } => {
                let ext = path.extension()?.to_string_lossy().to_lowercase();
                map.iter()
                    .find(|(key, _)| key.trim_start_matches('.').to_lowercase() == ext)
                    .map(|(_, folder)| PathBuf::from(folder))
            }
        }
    }

    /// Whether a folder directly in the target could be one of this rule's
    /// destinations (those are not walked into).
    fn is_bucket_name(&self, name: &str) -> bool {
        match self {
            Rule::ByType => TYPE_FOLDERS.iter().any(|f| f.eq_ignore_ascii_case(name)),
            Rule::ByDate { .. } => name.len() == 4 && name.chars().all(|c| c.is_ascii_digit()),
            Rule::ByExtension { map } => map.values().any(|f| f.eq_ignore_ascii_case(name)),
        }
    }

    fn describe(&self) -> &'static str {
        match self {
            Rule::ByType => "by type",
            Rule::ByDate {
                granularity: Granularity::Month,
            } => "by month",
            Rule::ByDate {
                granularity: Granularity::Year,
            } => "by year",
            Rule::ByExtension { .. } => "by extension",
        }
    }

    fn validate(&self) -> Result<(), ToolError> {
        if let Rule::ByExtension { map } = self {
            if map.is_empty() {
                return Err(ToolError::InvalidArgs("map may not be empty.".into()));
            }
            for (ext, folder) in map {
                let ext = ext.trim_start_matches('.');
                if ext.is_empty() || ext.contains(['\\', '/', '.', '*', '?']) {
                    return Err(ToolError::InvalidArgs(format!(
                        "\"{ext}\" is not an extension."
                    )));
                }
                core_files::shell::validate_name(folder)
                    .map_err(|why| ToolError::InvalidArgs(format!("folder \"{folder}\": {why}")))?;
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SortArgs {
    folder: PathBuf,
    rule: Rule,
    target: Option<PathBuf>,
    #[serde(default)]
    include_subfolders: bool,
}

/// `files_sort`.
pub struct SortTool {
    spec: ToolSpec,
    env: Env,
}

impl SortTool {
    pub(super) fn new(env: Env) -> Self {
        let spec = spec(
            "files_sort",
            "Sort a folder",
            "Plan sorting the files of a folder into subfolders: rule {kind: byType} (Images, \
             Videos, Documents...), {kind: byDate, granularity: month|year} (YYYY\\MM or YYYY \
             from the modified date) or {kind: byExtension, map: {pdf: 'PDFs'}}. Destination \
             folders go in `target` (default: the folder itself) and are created as needed. \
             Only files move, never folders; nothing is overwritten. Needs the user's approval; \
             undoable. At most 5000 steps per plan.",
            Tier::Change,
            json!({
                "type": "object",
                "properties": {
                    "folder": { "type": "string" },
                    "rule": {
                        "type": "object",
                        "properties": {
                            "kind": { "enum": ["byType", "byDate", "byExtension"] },
                            "granularity": { "enum": ["month", "year"] },
                            "map": { "type": "object", "additionalProperties": { "type": "string" } }
                        },
                        "required": ["kind"]
                    },
                    "target": { "type": "string" },
                    "includeSubfolders": { "type": "boolean" }
                },
                "required": ["folder", "rule"],
                "additionalProperties": false
            }),
        );
        Self { spec, env }
    }
}

impl Tool for SortTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: Value) -> Result<ToolOutcome, ToolError> {
        let args: SortArgs = parse(args)?;
        args.rule.validate()?;
        let folder = ctx.check_read(&args.folder)?;
        if !meta(&folder)?.is_some_and(|m| m.is_dir()) {
            return Err(ToolError::NotFound(format!(
                "The folder {}",
                folder.display()
            )));
        }
        let target = match &args.target {
            Some(target) => ctx.check_read(target)?,
            None => folder.clone(),
        };
        // The target need not exist yet, but its parent must be usable.
        let rule = &args.rule;
        let target_inside = !same_path(&target, &folder) && is_within(&target, &folder);
        let skip_dir = |dir: &Path| -> bool {
            // Never walk into the destinations: the target itself when it
            // is inside the folder, or bucket folders directly in it.
            (target_inside && is_within(dir, &target))
                || (dir.parent().is_some_and(|p| same_path(p, &target))
                    && rule.is_bucket_name(&name_of(dir)))
                // Folders agents may not change (e.g. .git) are not sorted.
                || ctx.check_write(dir).is_err()
        };
        let mut files = Vec::new();
        let depth = if args.include_subfolders {
            usize::MAX
        } else {
            1
        };
        let counts = walk(ctx, &folder, depth, &skip_dir, &mut |entry| {
            if !entry.is_dir {
                files.push((entry.path.clone(), entry.modified_ms));
            }
            Ok(true)
        })?;
        files.sort_by_key(|(path, _)| key(path));

        let mut planner = Planner::new(ctx, &self.env);
        let mut skipped_denied = counts.denied;
        let mut no_date = 0u64;
        let mut in_place = 0u64;
        let mut buckets = HashSet::new();
        let mut moves: Vec<(PathBuf, PathBuf)> = Vec::new();
        for (path, modified) in files {
            ctx.check_cancelled()?;
            match ctx.check_write(&path) {
                Ok(_) => {}
                // A Read root: say so instead of "nothing to sort".
                Err(err @ crate::policy::PolicyError::ReadOnly { .. }) => return Err(err.into()),
                Err(_) => {
                    skipped_denied += 1;
                    continue;
                }
            }
            let Some(bucket) = rule.bucket(&path, modified) else {
                if matches!(rule, Rule::ByDate { .. }) {
                    no_date += 1;
                }
                continue;
            };
            let dest_dir = target.join(&bucket);
            if path.parent().is_some_and(|p| same_path(p, &dest_dir)) {
                in_place += 1;
                continue;
            }
            buckets.insert(key(&dest_dir));
            moves.push((path, dest_dir));
            if moves.len() > super::MAX_STEPS {
                break;
            }
        }
        // Folders first, then the moves; the planner enforces MAX_STEPS.
        let mut dirs: Vec<PathBuf> = moves.iter().map(|(_, dir)| dir.clone()).collect();
        dirs.sort_by_key(|dir| key(dir));
        dirs.dedup_by(|a, b| same_path(a, b));
        for dir in &dirs {
            planner.mkdir_all(dir)?;
        }
        for (path, dir) in &moves {
            planner.move_into(path, dir, &name_of(path))?;
        }
        if planner.len() == 0 {
            // Nothing to change: an answer, not an error and not a plan
            // (ADR-005a).
            let skipped = skipped_denied + no_date;
            return Ok(ToolOutcome::Done(ToolResult {
                summary: format!(
                    "Nothing to sort in {}: {} already in place, {} skipped.",
                    folder.display(),
                    count(
                        usize::try_from(in_place).unwrap_or(usize::MAX),
                        "file is",
                        "files are"
                    ),
                    skipped
                ),
                data: json!({
                    "folder": folder,
                    "nothingToDo": true,
                    "inPlace": in_place,
                    "skipped": skipped,
                }),
            }));
        }
        let new_dirs = planner.created_count();
        let summary = format!(
            "Sort {} in {} {} into {} ({} new)",
            planner.moved_text(),
            name_of(&folder),
            rule.describe(),
            count(buckets.len(), "folder", "folders"),
            new_dirs
        );
        planner.finish(summary)
    }
}
