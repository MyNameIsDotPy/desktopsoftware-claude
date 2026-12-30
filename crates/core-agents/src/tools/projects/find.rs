// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! `projects_find`: git repositories and projects (by manifest) under a
//! folder.
//!
//! Only names are looked at; no file is opened. Every folder goes through
//! the policy before it is entered, so denied folders and links are
//! skipped, and build output and dependency folders (`node_modules`,
//! `target`...) are never entered.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::args::Args;
use super::manifest::{Kind, kind_of};
use super::{LIST_BUDGET, MAX_PATH_ARG, checked_dir_arg, done, read_spec, take_within};
use crate::error::ToolError;
use crate::tool::{Tool, ToolCtx, ToolOutcome, ToolSpec};

/// Depth searched when `maxDepth` is not given.
const DEFAULT_DEPTH: usize = 3;
/// Deepest search.
const MAX_DEPTH: usize = 6;
/// Most projects found.
const MAX_RESULTS: usize = 500;
/// Most folders looked at in one call.
const MAX_DIRS: usize = 20_000;
/// Folders never entered (any case).
const SKIP: &[&str] = &[
    "node_modules",
    "target",
    ".venv",
    "venv",
    "dist",
    "build",
    ".git",
    "__pycache__",
];

/// `projects_find`.
pub struct FindProjects {
    spec: ToolSpec,
}

impl FindProjects {
    pub fn new() -> Self {
        Self {
            spec: read_spec(
                "projects_find",
                "Find projects",
                "Git repositories and projects under `folder`, found by their manifests: Rust \
                 (Cargo.toml), Node (package.json), Python (pyproject.toml, requirements.txt), \
                 .NET (*.csproj, *.sln) and Go (go.mod). Searches `maxDepth` folders deep; \
                 never enters node_modules, target, .venv, dist or build. Paths are relative to \
                 `folder`.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "folder": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": MAX_PATH_ARG,
                            "description": "The folder to search, inside an allowed folder."
                        },
                        "maxDepth": {
                            "type": "integer",
                            "minimum": 1,
                            "maximum": MAX_DEPTH,
                            "default": DEFAULT_DEPTH,
                            "description": "How many folder levels below `folder` to search."
                        }
                    },
                    "required": ["folder"],
                    "additionalProperties": false
                }),
                false,
            ),
        }
    }
}

impl Default for FindProjects {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Project {
    /// Relative to `folder` (`.` for the folder itself).
    path: String,
    kinds: Vec<Kind>,
    git: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Data {
    folder: PathBuf,
    max_depth: usize,
    projects: Vec<Project>,
    /// Projects found (more than listed when `truncated`).
    found: usize,
    truncated: bool,
    /// The search stopped at the result or folder limit.
    search_stopped: bool,
    folders_scanned: usize,
    /// Folders not entered because the policy refuses them (links, secrets).
    folders_refused: usize,
}

fn relative(base: &Path, path: &Path) -> String {
    match path.strip_prefix(base) {
        Ok(rest) if rest.as_os_str().is_empty() => ".".to_owned(),
        Ok(rest) => rest.display().to_string(),
        Err(_) => path.display().to_string(),
    }
}

impl Tool for FindProjects {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: serde_json::Value) -> Result<ToolOutcome, ToolError> {
        let args = Args::parse(args, &["folder", "maxDepth"])?;
        let max_depth = args.limit("maxDepth", DEFAULT_DEPTH, MAX_DEPTH)?;
        let folder = checked_dir_arg(ctx, &args, "folder")?;

        let mut projects = Vec::new();
        let mut stack = vec![(folder.clone(), 0usize)];
        let (mut scanned, mut refused, mut stopped) = (0usize, 0usize, false);
        while let Some((dir, depth)) = stack.pop() {
            ctx.check_cancelled()?;
            if scanned >= MAX_DIRS || projects.len() >= MAX_RESULTS {
                stopped = true;
                break;
            }
            scanned += 1;
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut kinds = BTreeSet::new();
            let mut git = false;
            let mut subdirs = Vec::new();
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if name.eq_ignore_ascii_case(".git") {
                    // A folder, or a file in worktrees and submodules.
                    git = true;
                    continue;
                }
                if kind.is_file() {
                    if let Some(found) = kind_of(&name) {
                        kinds.insert(found);
                    }
                } else if kind.is_dir()
                    && !kind.is_symlink()
                    && depth < max_depth
                    && !SKIP.iter().any(|skip| name.eq_ignore_ascii_case(skip))
                {
                    subdirs.push(entry.path());
                }
            }
            if git || !kinds.is_empty() {
                projects.push(Project {
                    path: relative(&folder, &dir),
                    kinds: kinds.into_iter().collect(),
                    git,
                });
            }
            // Reverse so the stack pops them in name order.
            subdirs.sort();
            for sub in subdirs.into_iter().rev() {
                match ctx.check_read(&sub) {
                    Ok(sub) => stack.push((sub, depth + 1)),
                    Err(_) => refused += 1,
                }
            }
        }
        projects.sort_by_key(|p| p.path.to_lowercase());
        let found = projects.len();
        let listed = take_within(projects, MAX_RESULTS, LIST_BUDGET);
        let repos = listed.iter().filter(|p| p.git).count();
        let mut summary = format!(
            "Found {found} project{} under {} ({repos} git repositor{} listed)",
            if found == 1 { "" } else { "s" },
            folder.display(),
            if repos == 1 { "y" } else { "ies" }
        );
        if listed.len() < found {
            summary.push_str(&format!("; showing {}", listed.len()));
        }
        if stopped {
            summary.push_str("; the search stopped early, narrow it with a subfolder");
        }
        summary.push('.');
        done(
            summary,
            Data {
                folder,
                max_depth,
                truncated: listed.len() < found,
                projects: listed,
                found,
                search_stopped: stopped,
                folders_scanned: scanned,
                folders_refused: refused,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::testutil::TempRoot;
    use super::*;
    use crate::policy::Access;
    use serde_json::json;
    use std::sync::atomic::Ordering;

    fn find(root: &TempRoot, args: serde_json::Value) -> Result<crate::ToolResult, ToolError> {
        match FindProjects::new().call(&root.ctx(Access::Read), args)? {
            ToolOutcome::Done(result) => Ok(result),
            ToolOutcome::Plan(_) => panic!("a read tool planned"),
        }
    }

    fn fixture() -> TempRoot {
        let root = TempRoot::new("find");
        root.write("app/Cargo.toml", "[package]\nname = \"app\"\n");
        root.mkdir("app/.git");
        root.write("app/target/debug/inner/Cargo.toml", "");
        root.write("web/package.json", "{}");
        root.write("web/node_modules/dep/package.json", "{}");
        root.write("py/pyproject.toml", "");
        root.write("tools/dotnet/Tool.csproj", "<Project/>");
        root.write("tools/go/go.mod", "module x\n");
        root.write("worktree/.git", "gitdir: elsewhere\n");
        root.write("deep/a/b/c/d/Cargo.toml", "");
        root.write("notes/readme.md", "");
        root
    }

    fn paths(result: &crate::ToolResult) -> Vec<String> {
        result.data["projects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["path"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn finds_projects_and_repositories() {
        let root = fixture();
        let result = find(&root, json!({ "folder": root.path })).unwrap();
        assert_eq!(
            paths(&result),
            ["app", "py", r"tools\dotnet", r"tools\go", "web", "worktree"]
        );
        let projects = result.data["projects"].as_array().unwrap();
        assert_eq!(projects[0]["kinds"], json!(["rust"]));
        assert_eq!(projects[0]["git"], true);
        assert_eq!(projects[2]["kinds"], json!(["dotnet"]));
        assert_eq!(projects[4]["kinds"], json!(["node"]));
        assert_eq!(projects[5]["git"], true);
        assert_eq!(projects[5]["kinds"], json!([]));
        assert!(
            result.summary.starts_with("Found 6 projects under"),
            "{}",
            result.summary
        );
        assert!(result.summary.contains("2 git repositories"));
    }

    #[test]
    fn depth_is_respected() {
        let root = fixture();
        let result = find(&root, json!({ "folder": root.path, "maxDepth": 6 })).unwrap();
        assert!(paths(&result).contains(&r"deep\a\b\c\d".to_owned()));
        let result = find(&root, json!({ "folder": root.path, "maxDepth": 1 })).unwrap();
        assert_eq!(paths(&result), ["app", "py", "web", "worktree"]);
        for bad in [json!(0), json!(7), json!("3")] {
            let error = find(&root, json!({ "folder": root.path, "maxDepth": bad })).unwrap_err();
            assert!(matches!(error, ToolError::InvalidArgs(_)));
        }
    }

    #[test]
    fn the_folder_itself_can_be_a_project() {
        let root = fixture();
        let result = find(&root, json!({ "folder": root.join("web") })).unwrap();
        assert_eq!(paths(&result), ["."]);
    }

    #[test]
    fn denied_folders_are_not_entered() {
        let root = fixture();
        root.write(".ssh/Cargo.toml", "");
        root.write("x/AppData/proj/package.json", "{}");
        let result = find(&root, json!({ "folder": root.path })).unwrap();
        let found = paths(&result);
        assert!(
            !found
                .iter()
                .any(|p| p.contains(".ssh") || p.contains("AppData"))
        );
        assert_eq!(result.data["foldersRefused"], 2);
    }

    #[test]
    fn refuses_bad_folders() {
        let root = fixture();
        let error = find(&root, json!({ "folder": r"C:\Windows" })).unwrap_err();
        assert!(matches!(error, ToolError::Policy(_)));
        let error = find(&root, json!({})).unwrap_err();
        assert!(error.to_string().contains("\"folder\" is required"));
        let file = root.join("web/package.json");
        let error = find(&root, json!({ "folder": file })).unwrap_err();
        assert!(error.to_string().contains("must be a folder"));
        let error = find(&root, json!({ "folder": root.join("missing") })).unwrap_err();
        assert!(matches!(error, ToolError::NotFound(_)));
    }

    #[test]
    fn honours_cancel() {
        let root = fixture();
        let ctx = root.ctx(Access::Read);
        ctx.cancel.store(true, Ordering::Relaxed);
        let error = FindProjects::new()
            .call(&ctx, json!({ "folder": root.path }))
            .unwrap_err();
        assert_eq!(error, ToolError::Cancelled);
    }

    #[test]
    fn many_projects_stay_under_16_kb() {
        let root = TempRoot::new("many");
        for i in 0..600 {
            root.write(
                &format!("project-with-a-long-name-{i:04}/package.json"),
                "{}",
            );
        }
        let result = find(&root, json!({ "folder": root.path, "maxDepth": 1 })).unwrap();
        assert!(result.data.to_string().len() < super::super::MAX_OUTPUT);
        assert_eq!(result.data["truncated"], true);
        // The search stops at 500 projects.
        assert_eq!(result.data["searchStopped"], true);
        assert_eq!(result.data["found"], MAX_RESULTS);
    }
}
