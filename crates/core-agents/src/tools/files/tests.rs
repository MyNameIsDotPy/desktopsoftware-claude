// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Tests of the file tools. They only use temp folders they create (and one
//! tiny `core-agents-test-*` file sent to the Recycle Bin).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde_json::{Value, json};

use super::*;
use crate::plan::{PlanDraft, Step, Undoable};
use crate::policy::{
    ATTR_DIRECTORY, ATTR_RECALL_ON_DATA_ACCESS, ATTR_REPARSE_POINT, Access, FileInfo, PathPolicy,
    PolicyError, Root,
};
use crate::tool::{Risk, Source, ToolOutcome};

// ------------------------------------------------------------------ helpers

struct TempRoot {
    path: PathBuf,
}

impl TempRoot {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "core-agents-files-{name}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&path).unwrap();
        let path = std::fs::canonicalize(&path).unwrap();
        let path = PathBuf::from(path.to_string_lossy().trim_start_matches(r"\\?\"));
        Self { path }
    }

    fn join(&self, rest: &str) -> PathBuf {
        self.path.join(rest)
    }

    fn file(&self, rest: &str, content: &[u8]) -> PathBuf {
        let path = self.join(rest);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        path
    }

    fn dir(&self, rest: &str) -> PathBuf {
        let path = self.join(rest);
        std::fs::create_dir_all(&path).unwrap();
        path
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn policy(roots: &[(&TempRoot, Access)]) -> Arc<PathPolicy> {
    Arc::new(
        PathPolicy::for_tests(
            roots
                .iter()
                .map(|(root, access)| Root {
                    path: root.path.clone(),
                    access: *access,
                })
                .collect(),
        )
        .unwrap(),
    )
}

fn ctx_for(policy: Arc<PathPolicy>) -> ToolCtx {
    ToolCtx::new(
        Source::External {
            client: "test".into(),
        },
        policy,
        0,
    )
}

fn rw(root: &TempRoot) -> ToolCtx {
    ctx_for(policy(&[(root, Access::ReadWrite)]))
}

/// Real attributes, except for paths given fake ones (cloud placeholders
/// cannot be made in a test).
#[derive(Default)]
struct FakeAttrs(Vec<(PathBuf, FileInfo)>);

impl Attributes for FakeAttrs {
    fn info(&self, path: &Path) -> std::io::Result<Option<FileInfo>> {
        match self.0.iter().find(|(p, _)| same_path(p, path)) {
            Some((_, info)) => Ok(Some(*info)),
            None => System.info(path),
        }
    }
}

const TAG_ONEDRIVE: u32 = 0x9000_601A;

fn cloud_file(online_only: bool) -> FileInfo {
    FileInfo {
        attributes: ATTR_REPARSE_POINT
            | 0x20
            | if online_only {
                ATTR_RECALL_ON_DATA_ACCESS
            } else {
                0
            },
        reparse_tag: TAG_ONEDRIVE,
    }
}

fn cloud_dir() -> FileInfo {
    FileInfo {
        attributes: ATTR_REPARSE_POINT | ATTR_DIRECTORY,
        reparse_tag: TAG_ONEDRIVE,
    }
}

fn registry_with(attrs: Attrs) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    register_with(&mut registry, attrs).unwrap();
    registry
}

fn registry() -> ToolRegistry {
    registry_with(Arc::new(System))
}

fn call(
    registry: &ToolRegistry,
    ctx: &ToolCtx,
    tool: &str,
    args: Value,
) -> Result<ToolOutcome, ToolError> {
    registry.call(tool, ctx, args)
}

fn data(outcome: Result<ToolOutcome, ToolError>) -> Value {
    match outcome.unwrap() {
        ToolOutcome::Done(result) => result.data,
        ToolOutcome::Plan(_) => panic!("expected an answer, got a plan"),
    }
}

fn plan(outcome: Result<ToolOutcome, ToolError>) -> PlanDraft {
    match outcome.unwrap() {
        ToolOutcome::Plan(draft) => draft,
        ToolOutcome::Done(_) => panic!("expected a plan"),
    }
}

/// Runs every step; returns the journal of each.
fn run(
    registry: &ToolRegistry,
    ctx: &ToolCtx,
    draft: &PlanDraft,
) -> Result<Vec<(Step, Value)>, ToolError> {
    let mut done = Vec::new();
    for step in &draft.steps {
        let handler = registry.step_handler(&step.kind).unwrap();
        let journal = handler.run(ctx, step)?;
        done.push((step.clone(), journal));
    }
    Ok(done)
}

fn undo(registry: &ToolRegistry, ctx: &ToolCtx, done: &[(Step, Value)]) -> Result<(), ToolError> {
    for (step, journal) in done.iter().rev() {
        registry
            .step_handler(&step.kind)
            .unwrap()
            .undo(ctx, step, journal)?;
    }
    Ok(())
}

/// Every path under `dir` with kind, size and modified time.
fn snapshot(dir: &Path) -> BTreeMap<String, (bool, u64, Option<i64>)> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        for item in std::fs::read_dir(&current).unwrap() {
            let item = item.unwrap();
            let meta = std::fs::symlink_metadata(item.path()).unwrap();
            out.insert(
                item.path().display().to_string(),
                (meta.is_dir(), meta.len(), modified_ms(&meta)),
            );
            if meta.is_dir() {
                stack.push(item.path());
            }
        }
    }
    out
}

fn moves(draft: &PlanDraft) -> Vec<(String, String)> {
    draft
        .steps
        .iter()
        .filter(|s| s.kind == plan::kinds::MOVE)
        .map(|s| {
            (
                s.params["from"].as_str().unwrap().to_string(),
                s.params["to"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn s(path: &Path) -> String {
    path.display().to_string()
}

// --------------------------------------------------------------- read tools

#[test]
fn registers_every_tool_and_step() {
    let r = registry();
    let names: Vec<String> = r.specs().into_iter().map(|s| s.name).collect();
    for name in [
        "files_duplicates",
        "files_largest",
        "files_list",
        "files_mkdir",
        "files_move",
        "files_read_text",
        "files_recycle",
        "files_rename",
        "files_search",
        "files_sort",
        "files_stat",
    ] {
        assert!(names.contains(&name.to_string()), "{name}");
    }
    assert_eq!(
        r.step_handlers().kinds(),
        ["files.mkdir", "files.move", "files.recycle", "files.rename"]
    );
    let mut twice = registry();
    assert!(register(&mut twice).is_err());
}

#[test]
fn list_pages_and_hides_denied_entries() {
    let root = TempRoot::new("list");
    root.file("b.txt", b"bb");
    root.file("A.txt", b"a");
    root.dir("sub");
    root.file(".env", b"SECRET=1");
    root.dir(".ssh");
    let online = root.file("cloud.docx", b"x");
    let r = registry_with(Arc::new(FakeAttrs(vec![(
        online.clone(),
        cloud_file(true),
    )])));
    let ctx = rw(&root);
    let d = data(call(&r, &ctx, "files_list", json!({ "path": root.path })));
    let names: Vec<&str> = d["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["A.txt", "b.txt", "cloud.docx", "sub"]);
    assert_eq!(d["total"], 4);
    assert_eq!(d["skipped"]["denied"], 2);
    let cloud = &d["entries"][2];
    assert_eq!(cloud["isOnlineOnly"], true);
    assert_eq!(d["entries"][0]["isOnlineOnly"], false);
    assert_eq!(d["entries"][3]["kind"], "folder");
    // Paging.
    let d = data(call(
        &r,
        &ctx,
        "files_list",
        json!({ "path": root.path, "offset": 1, "limit": 2 }),
    ));
    let names: Vec<&str> = d["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["b.txt", "cloud.docx"]);
    assert!(
        call(
            &r,
            &ctx,
            "files_list",
            json!({ "path": root.path, "limit": 1001 })
        )
        .is_err()
    );
    // A file is not a folder; outside the root is refused.
    assert!(
        call(
            &r,
            &ctx,
            "files_list",
            json!({ "path": root.join("b.txt") })
        )
        .is_err()
    );
    let other = TempRoot::new("list-other");
    assert!(matches!(
        call(&r, &ctx, "files_list", json!({ "path": other.path })),
        Err(ToolError::Policy(PolicyError::OutsideRoots { .. }))
    ));
}

#[test]
fn search_by_glob_and_substring() {
    let root = TempRoot::new("search");
    root.file(r"a\Report 2024.pdf", b"x");
    root.file(r"a\b\report-old.PDF", b"x");
    root.file(r"a\notes.txt", b"x");
    root.file(r".aws\report.pdf", b"x");
    let r = registry();
    let ctx = rw(&root);
    let d = data(call(
        &r,
        &ctx,
        "files_search",
        json!({ "path": root.path, "pattern": "*.pdf" }),
    ));
    assert_eq!(d["results"].as_array().unwrap().len(), 2);
    assert_eq!(d["skipped"]["denied"], 1, "{d}");
    let d = data(call(
        &r,
        &ctx,
        "files_search",
        json!({ "path": root.path, "pattern": "report" }),
    ));
    assert_eq!(d["results"].as_array().unwrap().len(), 2);
    let d = data(call(
        &r,
        &ctx,
        "files_search",
        json!({ "path": root.path, "pattern": "report", "maxResults": 1 }),
    ));
    assert_eq!(d["results"].as_array().unwrap().len(), 1);
    assert_eq!(d["more"], true);
    let d = data(call(
        &r,
        &ctx,
        "files_search",
        json!({ "path": root.path, "pattern": "*.pdf", "maxDepth": 2 }),
    ));
    assert_eq!(d["results"].as_array().unwrap().len(), 1);
    assert_eq!(d["skipped"]["depthLimited"], true);
    assert!(
        call(
            &r,
            &ctx,
            "files_search",
            json!({ "path": root.path, "pattern": "x", "maxResults": 501 })
        )
        .is_err()
    );
    // Cancelled runs stop.
    ctx.cancel.store(true, Ordering::Relaxed);
    assert_eq!(
        call(
            &r,
            &ctx,
            "files_search",
            json!({ "path": root.path, "pattern": "x" })
        )
        .unwrap_err(),
        ToolError::Cancelled
    );
}

#[test]
fn stat_reports_details() {
    let root = TempRoot::new("stat");
    let file = root.file("a.txt", b"hello");
    let r = registry_with(Arc::new(FakeAttrs(vec![(file.clone(), cloud_file(true))])));
    let ctx = rw(&root);
    let d = data(call(&r, &ctx, "files_stat", json!({ "path": file })));
    assert_eq!(d["exists"], true);
    assert_eq!(d["kind"], "file");
    assert_eq!(d["size"], 5);
    assert_eq!(d["isCloudFile"], true);
    assert_eq!(d["isOnlineOnly"], true);
    let d = data(call(
        &r,
        &ctx,
        "files_stat",
        json!({ "path": root.join("missing") }),
    ));
    assert_eq!(d["exists"], false);
    assert!(matches!(
        call(
            &r,
            &ctx,
            "files_stat",
            json!({ "path": root.join(r".ssh\id_rsa") })
        ),
        Err(ToolError::Policy(PolicyError::Denied { .. }))
    ));
}

#[test]
fn read_text_decodes_and_refuses_binaries_and_online_only() {
    let root = TempRoot::new("text");
    let plain = root.file("a.txt", "héllo".as_bytes());
    let mut utf16 = vec![0xFF, 0xFE];
    utf16.extend("hi".encode_utf16().flat_map(|u| u.to_le_bytes()));
    let wide = root.file("w.txt", &utf16);
    let nul = root.file("b.log", b"a\0b");
    let exe = root.file("c.exe", b"text really");
    let big = root.file("big.txt", &vec![b'x'; 3 * 1024]);
    let online = root.file("cloud.txt", b"x");
    let r = registry_with(Arc::new(FakeAttrs(vec![(
        online.clone(),
        cloud_file(true),
    )])));
    let ctx = rw(&root);
    let d = data(call(&r, &ctx, "files_read_text", json!({ "path": plain })));
    assert_eq!(d["text"], "héllo");
    assert_eq!(d["encoding"], "utf-8");
    let d = data(call(&r, &ctx, "files_read_text", json!({ "path": wide })));
    assert_eq!(d["text"], "hi");
    assert_eq!(d["encoding"], "utf-16le");
    let d = data(call(
        &r,
        &ctx,
        "files_read_text",
        json!({ "path": big, "maxKb": 1 }),
    ));
    assert_eq!(d["bytesRead"], 1024);
    assert_eq!(d["truncated"], true);
    for path in [&nul, &exe] {
        let err = call(&r, &ctx, "files_read_text", json!({ "path": path })).unwrap_err();
        assert!(err.to_string().contains("binary"), "{err}");
    }
    let err = call(&r, &ctx, "files_read_text", json!({ "path": online })).unwrap_err();
    assert!(err.to_string().contains("online only"), "{err}");
    assert!(
        call(
            &r,
            &ctx,
            "files_read_text",
            json!({ "path": plain, "maxKb": 257 })
        )
        .is_err()
    );
    // Secrets are refused by the policy before anything is read.
    root.file(".env", b"SECRET=1");
    assert!(matches!(
        call(
            &r,
            &ctx,
            "files_read_text",
            json!({ "path": root.join(".env") })
        ),
        Err(ToolError::Policy(PolicyError::Denied { .. }))
    ));
}

#[test]
fn largest_files_first() {
    let root = TempRoot::new("largest");
    root.file("small.txt", &[1; 10]);
    root.file(r"sub\big.mp4", &[1; 300]);
    root.file(r"sub\mid.jpg", &[1; 100]);
    root.file(r".ssh\huge.bin", &[1; 1000]);
    let r = registry();
    let ctx = rw(&root);
    let d = data(call(
        &r,
        &ctx,
        "files_largest",
        json!({ "path": root.path, "top": 2 }),
    ));
    let names: Vec<&str> = d["largest"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["big.mp4", "mid.jpg"]);
    assert_eq!(d["totalFiles"], 3);
    assert_eq!(d["totalBytes"], 410);
    assert_eq!(d["categories"][0]["category"], "video");
    assert!(
        call(
            &r,
            &ctx,
            "files_largest",
            json!({ "path": root.path, "top": 201 })
        )
        .is_err()
    );
}

#[test]
fn duplicates_skip_online_only_files() {
    let root = TempRoot::new("dupes");
    let content = vec![7u8; 2048];
    root.file("a.bin.txt", &content);
    root.file(r"x\b.txt", &content);
    let online = root.file(r"y\c.txt", &content);
    root.file("other.txt", &[8u8; 2048]);
    root.file(r".ssh\d.txt", &content);
    let r = registry_with(Arc::new(FakeAttrs(vec![(
        online.clone(),
        cloud_file(true),
    )])));
    let ctx = rw(&root);
    let d = data(call(
        &r,
        &ctx,
        "files_duplicates",
        json!({ "path": root.path }),
    ));
    let groups = d["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1, "{d}");
    assert_eq!(groups[0]["files"].as_array().unwrap().len(), 2);
    assert_eq!(groups[0]["wastedBytes"], 2048);
    assert_eq!(d["skippedOnlineOnly"], 1);
    assert_eq!(d["skipped"]["denied"], 1);
    // Small files are ignored by default.
    let small = TempRoot::new("dupes-small");
    small.file("a.txt", b"same");
    small.file("b.txt", b"same");
    let ctx = rw(&small);
    let d = data(call(
        &r,
        &ctx,
        "files_duplicates",
        json!({ "path": small.path }),
    ));
    assert_eq!(d["totalGroups"], 0);
    let d = data(call(
        &r,
        &ctx,
        "files_duplicates",
        json!({ "path": small.path, "minSize": 1 }),
    ));
    assert_eq!(d["totalGroups"], 1);
}

// ------------------------------------------------------------- change tools

#[test]
fn move_picks_free_names_and_never_overwrites() {
    let root = TempRoot::new("move");
    let a = root.file(r"x\a.txt", b"from x");
    let b = root.file(r"y\a.txt", b"from y");
    let existing = root.file(r"dest\a.txt", b"already here");
    let r = registry();
    let ctx = rw(&root);
    let draft = plan(call(
        &r,
        &ctx,
        "files_move",
        json!({ "items": [ { "from": a, "toFolder": root.join("dest") }, { "from": b, "toFolder": root.join("dest") } ] }),
    ));
    assert_eq!(
        moves(&draft),
        [
            (s(&a), s(&root.join(r"dest\a (2).txt"))),
            (s(&b), s(&root.join(r"dest\a (3).txt")))
        ]
    );
    assert_eq!(draft.fingerprints.len(), 2);
    assert_eq!(draft.undoable, Undoable::Yes);
    assert_eq!(draft.summary, "Move 2 files from 2 folders into 1 folder");
    // Something appears at the destination before the plan runs: refused.
    std::fs::write(root.join(r"dest\a (2).txt"), b"new").unwrap();
    let err = run(&r, &ctx, &draft).unwrap_err();
    assert!(err.to_string().contains("nothing was overwritten"), "{err}");
    assert_eq!(std::fs::read(root.join(r"dest\a (2).txt")).unwrap(), b"new");
    assert_eq!(std::fs::read(&existing).unwrap(), b"already here");
    assert!(a.exists());
}

#[test]
fn move_runs_and_undoes() {
    let root = TempRoot::new("undo");
    let a = root.file(r"in\a.txt", b"a");
    root.dir("out");
    let r = registry();
    let ctx = rw(&root);
    let to = root.join(r"out\renamed.txt");
    let draft = plan(call(
        &r,
        &ctx,
        "files_move",
        json!({ "items": [ { "from": a, "to": to } ] }),
    ));
    let done = run(&r, &ctx, &draft).unwrap();
    assert!(!a.exists() && to.exists());
    undo(&r, &ctx, &done).unwrap();
    assert!(a.exists() && !to.exists());

    // Refused when the moved item changed since.
    let done = run(&r, &ctx, &draft).unwrap();
    std::fs::write(&to, b"changed, longer").unwrap();
    let err = undo(&r, &ctx, &done).unwrap_err();
    assert!(err.to_string().contains("has changed"), "{err}");
    assert!(to.exists() && !a.exists());

    // Refused when something new is where it came from.
    std::fs::write(&to, b"a").unwrap();
    let draft = plan(call(
        &r,
        &ctx,
        "files_move",
        json!({ "items": [ { "from": to, "toFolder": root.join("in") } ] }),
    ));
    let done = run(&r, &ctx, &draft).unwrap();
    std::fs::write(&to, b"new one").unwrap();
    let err = undo(&r, &ctx, &done).unwrap_err();
    assert!(err.to_string().contains("Something new"), "{err}");
    assert_eq!(std::fs::read(&to).unwrap(), b"new one");
}

#[test]
fn move_refusals() {
    let root = TempRoot::new("refuse");
    let readonly = TempRoot::new("refuse-read");
    let other = TempRoot::new("refuse-other");
    let a = root.file("a.txt", b"a");
    let ro_file = readonly.file("r.txt", b"r");
    let outside = other.file("o.txt", b"o");
    root.file(".env", b"S=1");
    root.file(r"proj\.git\HEAD", b"ref");
    root.file(r"proj\src.rs", b"fn main() {}");
    let ctx = ctx_for(policy(&[
        (&root, Access::ReadWrite),
        (&readonly, Access::Read),
    ]));
    let r = registry();
    let mv = |from: &Path, to: &Path| {
        call(
            &r,
            &ctx,
            "files_move",
            json!({ "items": [ { "from": from, "toFolder": to } ] }),
        )
    };
    root.dir("dest");
    assert!(matches!(
        mv(&outside, &root.join("dest")),
        Err(ToolError::Policy(PolicyError::OutsideRoots { .. }))
    ));
    assert!(matches!(
        mv(&ro_file, &root.join("dest")),
        Err(ToolError::Policy(PolicyError::ReadOnly { .. }))
    ));
    assert!(matches!(
        mv(&a, &readonly.path),
        Err(ToolError::Policy(PolicyError::ReadOnly { .. }))
    ));
    assert!(matches!(
        mv(&root.join(".env"), &root.join("dest")),
        Err(ToolError::Policy(PolicyError::Denied { .. }))
    ));
    assert!(matches!(
        mv(&root.path, &root.join("dest")),
        Err(ToolError::Policy(PolicyError::RootItself { .. }))
    ));
    // A folder holding git internals is not moved as a whole.
    let err = mv(&root.join("proj"), &root.join("dest")).unwrap_err();
    assert!(
        err.to_string().contains("because of something inside it"),
        "{err}"
    );
    // Into itself, missing source, missing folder, bad name.
    root.dir(r"box\inner");
    assert!(mv(&root.join("box"), &root.join(r"box\inner")).is_err());
    assert!(matches!(
        mv(&root.join("nope.txt"), &root.join("dest")),
        Err(ToolError::NotFound(_))
    ));
    assert!(matches!(
        mv(&a, &root.join("nodir")),
        Err(ToolError::NotFound(_))
    ));
    assert!(
        call(
            &r,
            &ctx,
            "files_move",
            json!({ "items": [ { "from": a, "to": root.join("bad:name") } ] })
        )
        .is_err()
    );
    assert!(
        call(
            &r,
            &ctx,
            "files_move",
            json!({ "items": [ { "from": a } ] })
        )
        .is_err()
    );
    // The same source twice.
    assert!(call(&r, &ctx, "files_move", json!({ "items": [ { "from": a, "toFolder": root.join("dest") }, { "from": a, "toFolder": root.join("dest") } ] })).is_err());
}

#[test]
fn handlers_check_the_policy_again() {
    let root = TempRoot::new("recheck");
    let a = root.file("a.txt", b"a");
    root.dir("dest");
    let r = registry();
    let draft = plan(call(
        &r,
        &rw(&root),
        "files_move",
        json!({ "items": [ { "from": a, "toFolder": root.join("dest") } ] }),
    ));
    // The root became read-only after planning.
    let ctx = ctx_for(policy(&[(&root, Access::Read)]));
    assert!(matches!(
        run(&r, &ctx, &draft),
        Err(ToolError::Policy(PolicyError::ReadOnly { .. }))
    ));
    assert!(a.exists());
}

#[test]
fn onedrive_items_move_within_onedrive_only() {
    let root = TempRoot::new("cloud");
    let cloud = root.dir("OneDrive");
    let file = root.file(r"OneDrive\online.docx", b"x");
    let inside = root.dir(r"OneDrive\Archive");
    root.dir("Local");
    let attrs: Attrs = Arc::new(FakeAttrs(vec![
        (cloud.clone(), cloud_dir()),
        (inside.clone(), cloud_dir()),
        (file.clone(), cloud_file(true)),
    ]));
    let r = registry_with(attrs);
    let ctx = rw(&root);
    // Within OneDrive: allowed (nothing is downloaded).
    let draft = plan(call(
        &r,
        &ctx,
        "files_move",
        json!({ "items": [ { "from": file, "toFolder": inside } ] }),
    ));
    assert_eq!(draft.steps.len(), 1);
    // Out of OneDrive: refused.
    let err = call(
        &r,
        &ctx,
        "files_move",
        json!({ "items": [ { "from": file, "toFolder": root.join("Local") } ] }),
    )
    .unwrap_err();
    assert!(err.to_string().contains("download"), "{err}");
}

#[test]
fn mkdir_and_undo_only_when_empty() {
    let root = TempRoot::new("mkdir");
    let r = registry();
    let ctx = rw(&root);
    let target = root.join(r"a\b");
    let draft = plan(call(&r, &ctx, "files_mkdir", json!({ "paths": [target] })));
    assert_eq!(draft.steps.len(), 2);
    assert_eq!(draft.steps[0].params["path"], json!(root.join("a")));
    assert_eq!(draft.summary, "Create 2 folders in a");
    let done = run(&r, &ctx, &draft).unwrap();
    assert!(target.is_dir());
    undo(&r, &ctx, &done).unwrap();
    assert!(!root.join("a").exists());
    // Not empty any more: kept.
    let done = run(&r, &ctx, &draft).unwrap();
    std::fs::write(target.join("keep.txt"), b"k").unwrap();
    let err = undo(&r, &ctx, &done).unwrap_err();
    assert!(err.to_string().contains("not empty"), "{err}");
    assert!(target.join("keep.txt").exists());
    // Existing folders are refused at planning.
    assert!(call(&r, &ctx, "files_mkdir", json!({ "paths": [target] })).is_err());
    assert!(
        call(
            &r,
            &ctx,
            "files_mkdir",
            json!({ "paths": [root.join("CON")] })
        )
        .is_err()
    );
}

#[test]
fn rename_validates_names() {
    let root = TempRoot::new("rename");
    let a = root.file("a.txt", b"a");
    root.file("taken.txt", b"t");
    let r = registry();
    let ctx = rw(&root);
    for bad in ["b:c.txt", "CON", "x.", "a/b", "", "nul.txt"] {
        assert!(
            call(
                &r,
                &ctx,
                "files_rename",
                json!({ "path": a, "newName": bad })
            )
            .is_err(),
            "{bad}"
        );
    }
    let err = call(
        &r,
        &ctx,
        "files_rename",
        json!({ "path": a, "newName": "taken.txt" }),
    )
    .unwrap_err();
    assert!(err.to_string().contains("already exists"), "{err}");
    assert!(
        call(
            &r,
            &ctx,
            "files_rename",
            json!({ "path": a, "newName": ".env" })
        )
        .is_err()
    );
    // A change of case is allowed.
    let draft = plan(call(
        &r,
        &ctx,
        "files_rename",
        json!({ "path": a, "newName": "A.txt" }),
    ));
    assert_eq!(draft.summary, "Rename a.txt to A.txt");
    let done = run(&r, &ctx, &draft).unwrap();
    let names: Vec<String> = std::fs::read_dir(&root.path)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert!(names.contains(&"A.txt".to_string()), "{names:?}");
    undo(&r, &ctx, &done).unwrap();
    // An ordinary rename and its undo.
    let draft = plan(call(
        &r,
        &ctx,
        "files_rename",
        json!({ "path": a, "newName": "b.txt" }),
    ));
    let done = run(&r, &ctx, &draft).unwrap();
    assert!(root.join("b.txt").exists() && !a.exists());
    undo(&r, &ctx, &done).unwrap();
    assert!(a.exists());
}

#[test]
fn recycle_sends_to_the_bin_and_is_not_undoable() {
    let root = TempRoot::new("recycle");
    let file = root.file(
        &format!("core-agents-test-{}.txt", uuid::Uuid::new_v4().simple()),
        b"x",
    );
    let r = registry();
    let ctx = rw(&root);
    let draft = plan(call(&r, &ctx, "files_recycle", json!({ "paths": [file] })));
    assert_eq!(draft.undoable, Undoable::No);
    assert!(!draft.steps[0].undoable);
    assert_eq!(draft.steps[0].risk, Risk::High);
    assert!(
        draft.steps[0]
            .describe
            .contains("restore it from the Recycle Bin")
    );
    assert!(file.exists(), "planning must not recycle");
    let done = run(&r, &ctx, &draft).unwrap();
    assert!(!file.exists());
    let err = undo(&r, &ctx, &done).unwrap_err();
    assert!(err.to_string().contains("restore it from there"), "{err}");
    // The root itself and secrets are refused.
    assert!(matches!(
        call(&r, &ctx, "files_recycle", json!({ "paths": [root.path] })),
        Err(ToolError::Policy(PolicyError::RootItself { .. }))
    ));
    root.file(r".ssh\id_rsa", b"k");
    assert!(
        call(
            &r,
            &ctx,
            "files_recycle",
            json!({ "paths": [root.join(r".ssh\id_rsa")] })
        )
        .is_err()
    );
}

// ---------------------------------------------------------------- files_sort

#[test]
fn sort_by_type() {
    let root = TempRoot::new("sort-type");
    root.file("a.jpg", b"1");
    root.file("b.pdf", b"2");
    root.file("c.xyz", b"3");
    root.file(r"sub\d.mp3", b"4");
    root.dir("Images");
    let r = registry();
    let ctx = rw(&root);
    let draft = plan(call(
        &r,
        &ctx,
        "files_sort",
        json!({ "folder": root.path, "rule": { "kind": "byType" } }),
    ));
    let kinds: Vec<&str> = draft.steps.iter().map(|s| s.kind.as_str()).collect();
    assert_eq!(
        kinds,
        [
            "files.mkdir",
            "files.mkdir",
            "files.move",
            "files.move",
            "files.move"
        ]
    );
    assert!(
        draft.summary.starts_with("Sort 3 files in "),
        "{}",
        draft.summary
    );
    run(&r, &ctx, &draft).unwrap();
    assert!(root.join(r"Images\a.jpg").exists());
    assert!(root.join(r"Documents\b.pdf").exists());
    assert!(root.join(r"Other\c.xyz").exists());
    // Without includeSubfolders, subfolders stay as they are.
    assert!(root.join(r"sub\d.mp3").exists());
    // Sorted already: nothing to do.
    assert!(
        call(
            &r,
            &ctx,
            "files_sort",
            json!({ "folder": root.path, "rule": { "kind": "byType" } })
        )
        .is_err()
    );
    // With subfolders: d.mp3 moves, the bucket folders are not walked.
    let draft = plan(call(
        &r,
        &ctx,
        "files_sort",
        json!({ "folder": root.path, "rule": { "kind": "byType" }, "includeSubfolders": true }),
    ));
    assert_eq!(
        moves(&draft),
        [(s(&root.join(r"sub\d.mp3")), s(&root.join(r"Music\d.mp3")))]
    );
}

#[test]
fn sort_by_date_and_extension() {
    let root = TempRoot::new("sort-date");
    let photo = root.file("photo.jpg", b"1");
    let doc = root.file("doc.pdf", b"2");
    // 2021-06-15 12:00 UTC: June in every time zone.
    let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_623_758_400);
    for path in [&photo, &doc] {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(when)
            .unwrap();
    }
    let r = registry();
    let ctx = rw(&root);
    let draft = plan(call(
        &r,
        &ctx,
        "files_sort",
        json!({ "folder": root.path, "rule": { "kind": "byDate" } }),
    ));
    let m = moves(&draft);
    assert!(m.iter().all(|(_, to)| to.contains(r"\2021\06\")), "{m:?}");
    let draft = plan(call(
        &r,
        &ctx,
        "files_sort",
        json!({ "folder": root.path, "rule": { "kind": "byDate", "granularity": "year" } }),
    ));
    assert!(
        moves(&draft)
            .iter()
            .all(|(_, to)| to.contains(r"\2021\") && !to.contains(r"\06\"))
    );
    let draft = plan(call(
        &r,
        &ctx,
        "files_sort",
        json!({ "folder": root.path, "rule": { "kind": "byExtension", "map": { ".PDF": "PDFs" } } }),
    ));
    assert_eq!(moves(&draft), [(s(&doc), s(&root.join(r"PDFs\doc.pdf")))]);
    assert!(call(&r, &ctx, "files_sort", json!({ "folder": root.path, "rule": { "kind": "byExtension", "map": { "pdf": "a:b" } } })).is_err());
    assert!(
        call(
            &r,
            &ctx,
            "files_sort",
            json!({ "folder": root.path, "rule": { "kind": "byExtension", "map": {} } })
        )
        .is_err()
    );
}

#[test]
fn sort_never_moves_the_destination_into_itself() {
    let root = TempRoot::new("sort-inside");
    root.file("new.png", b"1");
    root.file(r"Sorted\Images\old.png", b"2");
    root.file(r"Sorted\Documents\old.pdf", b"3");
    root.file(r"deep\x.pdf", b"4");
    let r = registry();
    let ctx = rw(&root);
    let draft = plan(call(
        &r,
        &ctx,
        "files_sort",
        json!({ "folder": root.path, "rule": { "kind": "byType" }, "target": root.join("Sorted"), "includeSubfolders": true }),
    ));
    let m = moves(&draft);
    assert_eq!(
        m,
        [
            (
                s(&root.join(r"deep\x.pdf")),
                s(&root.join(r"Sorted\Documents\x.pdf"))
            ),
            (
                s(&root.join("new.png")),
                s(&root.join(r"Sorted\Images\new.png"))
            ),
        ]
    );
    assert!(
        draft.steps.iter().all(|s| s.kind == "files.move"),
        "the folders exist already"
    );
}

#[test]
fn sort_is_limited_to_5000_steps() {
    let root = TempRoot::new("sort-limit");
    for i in 0..=MAX_STEPS {
        std::fs::write(root.join(&format!("f{i}.txt")), b"").unwrap();
    }
    let r = registry();
    let ctx = rw(&root);
    let err = call(
        &r,
        &ctx,
        "files_sort",
        json!({ "folder": root.path, "rule": { "kind": "byType" } }),
    )
    .unwrap_err();
    assert!(err.to_string().contains("5000"), "{err}");
    assert!(err.to_string().contains("Narrow it down"), "{err}");
}

#[test]
fn sort_refusals() {
    let root = TempRoot::new("sort-refuse");
    root.file("a.txt", b"a");
    root.file(".env", b"S=1");
    root.file(r"proj\.git\config", b"c");
    let r = registry();
    // A Read root.
    let ctx = ctx_for(policy(&[(&root, Access::Read)]));
    assert!(matches!(
        call(
            &r,
            &ctx,
            "files_sort",
            json!({ "folder": root.path, "rule": { "kind": "byType" } })
        ),
        Err(ToolError::Policy(PolicyError::ReadOnly { .. }))
    ));
    // Denied files and git internals are left alone.
    let ctx = rw(&root);
    let draft = plan(call(
        &r,
        &ctx,
        "files_sort",
        json!({ "folder": root.path, "rule": { "kind": "byType" }, "includeSubfolders": true }),
    ));
    assert_eq!(
        moves(&draft),
        [(s(&root.join("a.txt")), s(&root.join(r"Documents\a.txt")))]
    );
}

#[test]
fn planning_changes_nothing() {
    let root = TempRoot::new("snapshot");
    let a = root.file("a.jpg", b"a");
    root.file(r"sub\b.pdf", b"b");
    let c = root.file(
        &format!("core-agents-test-{}.txt", uuid::Uuid::new_v4().simple()),
        b"c",
    );
    let r = registry();
    let ctx = rw(&root);
    let before = snapshot(&root.path);
    for (tool, args) in [
        (
            "files_move",
            json!({ "items": [ { "from": a, "toFolder": root.join("sub") } ] }),
        ),
        (
            "files_mkdir",
            json!({ "paths": [root.join(r"new\deeper")] }),
        ),
        ("files_rename", json!({ "path": a, "newName": "z.jpg" })),
        ("files_recycle", json!({ "paths": [c] })),
        (
            "files_sort",
            json!({ "folder": root.path, "rule": { "kind": "byType" }, "includeSubfolders": true }),
        ),
        (
            "files_sort",
            json!({ "folder": root.path, "rule": { "kind": "byDate" }, "target": root.join("by-date") }),
        ),
    ] {
        plan(call(&r, &ctx, tool, args));
        assert_eq!(snapshot(&root.path), before, "{tool} changed the disk");
    }
}

// ------------------------------------------------------------- with engine

#[test]
fn sort_through_the_engine_and_undo() {
    use crate::approval::WaitMode;
    use crate::engine::{ApproveOutcome, CallOutcome, Engine, EngineParts, USER_ACTOR};
    use crate::store::{AgentStore, PlanState};

    let root = TempRoot::new("engine");
    let a = root.file("a.jpg", b"a");
    let b = root.file("b.pdf", b"b");
    let policy = policy(&[(&root, Access::ReadWrite)]);
    let engine = Engine::new(EngineParts::new(
        Arc::new(registry()),
        Arc::new(AgentStore::open_in_memory().unwrap()),
        policy.clone(),
    ));
    let ctx = ctx_for(policy);
    let outcome = engine
        .call_tool(
            &ctx,
            "files_sort",
            json!({ "folder": root.path, "rule": { "kind": "byType" } }),
            WaitMode::Queue,
            &mut |_| {},
        )
        .unwrap();
    let CallOutcome::Plan(planned) = outcome else {
        panic!("expected a plan");
    };
    assert_eq!(planned.state, PlanState::Pending);
    assert!(a.exists() && b.exists(), "nothing runs before approval");
    let record = engine.store().get_plan(&planned.plan_id).unwrap().unwrap();
    let approved = engine
        .approve(&planned.plan_id, &record.plan.hash, USER_ACTOR)
        .unwrap();
    let ApproveOutcome::Executed(report) = approved else {
        panic!("nobody was waiting, so the plan runs here");
    };
    assert_eq!(report.state, PlanState::Done, "{report:?}");
    assert!(root.join(r"Images\a.jpg").exists());
    assert!(root.join(r"Documents\b.pdf").exists());
    let undone = engine.undo_plan(&planned.plan_id, USER_ACTOR).unwrap();
    assert_eq!(undone.undone.len(), 4, "{undone:?}");
    assert!(a.exists() && b.exists());
    assert!(!root.join("Images").exists() && !root.join("Documents").exists());
}
