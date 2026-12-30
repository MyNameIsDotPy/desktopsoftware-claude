// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! `projects_git_status`, through the `git` command line with read-only
//! commands only.
//!
//! Every git command line is built from [`GitQuery`]: the type is the
//! allowlist, and nothing else in this crate starts git. Each command gets
//! the same safety options: no optional locks (so `status` does not write
//! the index), no fsmonitor or hooks (which could start a program the
//! repository's config names), no pager, no prompts, no colour, no network
//! transports, and `GIT_DIR`/`GIT_WORK_TREE` from the environment removed.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;

use super::args::Args;
use super::runner::{CommandOutput, CommandRunner, CommandSpec};
use super::{checked_dir, cut, done, path_schema, read_spec};
use crate::error::ToolError;
use crate::tool::{Tool, ToolCtx, ToolOutcome, ToolSpec};

/// Each git command stops after this long.
const TIMEOUT: Duration = Duration::from_secs(20);
/// Most bytes kept of a git command's output (status of a huge tree).
const MAX_GIT_OUTPUT: usize = 8 * 1024 * 1024;
/// Most branches listed as unpushed or without upstream.
const MAX_BRANCHES: usize = 50;

/// Options put before every git subcommand.
const SAFETY: &[&str] = &[
    "--no-pager",
    "--no-optional-locks",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.hooksPath=NUL",
    "-c",
    "core.untrackedCache=false",
    "-c",
    "color.ui=never",
    "-c",
    "protocol.allow=never",
    "-c",
    "core.quotePath=false",
];

/// The git subcommands that may ever run.
pub(super) const ALLOWED_SUBCOMMANDS: &[&str] =
    &["rev-parse", "status", "for-each-ref", "stash", "log"];

/// A read-only git query: the only way to build a git command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GitQuery {
    /// `rev-parse --show-toplevel`: the repository's top folder.
    TopLevel,
    /// `status --porcelain=v2 --branch`: branch, ahead/behind, changes.
    Status,
    /// `for-each-ref refs/heads`: local branches with their upstream.
    Branches,
    /// `stash list`: one line per stash.
    Stashes,
    /// `log -n 1`: the last commit.
    LastCommit,
}

impl GitQuery {
    /// Every query, for the allowlist test.
    #[cfg(test)]
    pub const ALL: [GitQuery; 5] = [
        Self::TopLevel,
        Self::Status,
        Self::Branches,
        Self::Stashes,
        Self::LastCommit,
    ];

    fn subcommand(self) -> &'static [&'static str] {
        match self {
            Self::TopLevel => &["rev-parse", "--show-toplevel"],
            Self::Status => &[
                "status",
                "--porcelain=v2",
                "--branch",
                "--untracked-files=normal",
                "--ignore-submodules=dirty",
            ],
            Self::Branches => &[
                "for-each-ref",
                "--format=%(refname:short)%00%(upstream:short)%00%(upstream:track)",
                "refs/heads",
            ],
            Self::Stashes => &["stash", "list", "--format=%gd"],
            Self::LastCommit => &["log", "-n", "1", "--format=%h%x00%ct%x00%s"],
        }
    }

    /// The full argument list: safety options, then the subcommand.
    pub fn args(self) -> Vec<String> {
        SAFETY
            .iter()
            .chain(self.subcommand())
            .map(|arg| (*arg).to_owned())
            .collect()
    }

    /// The command for this query in `repo`.
    pub fn spec(self, repo: &Path) -> CommandSpec {
        CommandSpec {
            program: "git".to_owned(),
            args: self.args(),
            cwd: repo.to_path_buf(),
            env: [
                ("GIT_PAGER", ""),
                ("PAGER", ""),
                ("GIT_TERMINAL_PROMPT", "0"),
                ("GIT_OPTIONAL_LOCKS", "0"),
                ("GCM_INTERACTIVE", "never"),
                ("GIT_ASKPASS", ""),
                ("SSH_ASKPASS", ""),
                ("LC_ALL", "C"),
            ]
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
            env_remove: [
                "GIT_DIR",
                "GIT_WORK_TREE",
                "GIT_INDEX_FILE",
                "GIT_EXTERNAL_DIFF",
            ]
            .iter()
            .map(|name| (*name).to_owned())
            .collect(),
            timeout: TIMEOUT,
            max_output: MAX_GIT_OUTPUT,
        }
    }
}

/// Runs `query` in `repo`; a failure is a readable sentence with git's own
/// first error line.
pub(super) fn run_git(
    runner: &dyn CommandRunner,
    ctx: &ToolCtx,
    repo: &Path,
    query: GitQuery,
) -> Result<CommandOutput, ToolError> {
    // Belt and braces: the enum is the allowlist, and this checks it.
    if !ALLOWED_SUBCOMMANDS.contains(&query.subcommand()[0]) {
        return Err(ToolError::Failed(
            "That git command is not allowed.".to_owned(),
        ));
    }
    let output = runner.run(ctx, &query.spec(repo)).map_err(|error| match error {
        ToolError::NotFound(_) => ToolError::Failed(
            "Git is not installed or not on PATH; install Git for Windows to read repository status."
                .to_owned(),
        ),
        other => other,
    })?;
    if output.timed_out {
        return Err(ToolError::Failed(format!(
            "git {} took longer than {} seconds and was stopped.",
            query.subcommand()[0],
            TIMEOUT.as_secs()
        )));
    }
    Ok(output)
}

/// git's first error line, for messages.
fn first_error(output: &CommandOutput) -> String {
    let line = output
        .stderr
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("no error message");
    cut(line.trim_start_matches("fatal: "), 200)
}

/// Changes by kind.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Kinds {
    pub modified: usize,
    pub added: usize,
    pub deleted: usize,
    pub renamed: usize,
    pub copied: usize,
    pub type_changed: usize,
}

/// What `status --porcelain=v2 --branch` says.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Status {
    /// The branch; `None` when detached.
    pub branch: Option<String>,
    pub upstream: Option<String>,
    pub ahead: Option<u64>,
    pub behind: Option<u64>,
    /// Files with staged changes.
    pub staged: usize,
    /// Files with unstaged changes.
    pub unstaged: usize,
    pub conflicted: usize,
    pub untracked: usize,
    pub kinds: Kinds,
}

pub(super) fn parse_status(text: &str) -> Status {
    let mut status = Status::default();
    for line in text.lines() {
        if let Some(header) = line.strip_prefix("# ") {
            let (key, value) = header.split_once(' ').unwrap_or((header, ""));
            match key {
                "branch.head" if value != "(detached)" => status.branch = Some(value.to_owned()),
                "branch.upstream" => status.upstream = Some(value.to_owned()),
                "branch.ab" => {
                    for part in value.split_whitespace() {
                        if let Some(n) = part.strip_prefix('+') {
                            status.ahead = n.parse().ok();
                        } else if let Some(n) = part.strip_prefix('-') {
                            status.behind = n.parse().ok();
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        let mut fields = line.splitn(3, ' ');
        let kind = fields.next().unwrap_or("");
        let xy: Vec<char> = fields.next().unwrap_or("").chars().collect();
        match kind {
            "1" | "2" if xy.len() == 2 => {
                let (x, y) = (xy[0], xy[1]);
                status.staged += usize::from(x != '.');
                status.unstaged += usize::from(y != '.');
                let k = &mut status.kinds;
                if kind == "2" {
                    if x == 'C' {
                        k.copied += 1;
                    } else {
                        k.renamed += 1;
                    }
                } else if x == 'A' {
                    k.added += 1;
                } else if x == 'D' || y == 'D' {
                    k.deleted += 1;
                } else if x == 'T' || y == 'T' {
                    k.type_changed += 1;
                } else {
                    k.modified += 1;
                }
            }
            "u" => status.conflicted += 1,
            "?" => status.untracked += 1,
            _ => {}
        }
    }
    status
}

/// A local branch from `for-each-ref`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Branch {
    pub name: String,
    pub upstream: Option<String>,
    /// Commits not on the upstream (`None` without one).
    pub ahead: Option<u64>,
    pub behind: Option<u64>,
    /// The upstream branch was deleted.
    pub upstream_gone: bool,
}

pub(super) fn parse_branches(text: &str) -> Vec<Branch> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let mut parts = line.split('\0');
            let name = parts.next().unwrap_or("").to_owned();
            let upstream = parts
                .next()
                .filter(|upstream| !upstream.is_empty())
                .map(str::to_owned);
            let track = parts.next().unwrap_or("");
            let number = |word: &str| {
                track
                    .split(['[', ']', ','])
                    .map(str::trim)
                    .find_map(|part| part.strip_prefix(word)?.trim().parse::<u64>().ok())
            };
            let has_upstream = upstream.is_some();
            Branch {
                name,
                ahead: has_upstream.then(|| number("ahead").unwrap_or(0)),
                behind: has_upstream.then(|| number("behind").unwrap_or(0)),
                upstream,
                upstream_gone: track.contains("gone"),
            }
        })
        .collect()
}

/// `projects_git_status`.
pub struct GitStatus {
    spec: ToolSpec,
    runner: Arc<dyn CommandRunner>,
}

impl GitStatus {
    /// The tool, starting git through `runner`.
    pub fn new(runner: Arc<dyn CommandRunner>) -> Self {
        Self {
            spec: read_spec(
                "projects_git_status",
                "Git status",
                "The state of the git repository at `path` (read-only git commands only): \
                 branch and upstream, commits ahead/behind, changed files counted by kind \
                 (staged, unstaged, conflicted, untracked; modified, added, deleted, renamed), \
                 local branches with unpushed commits or no upstream, and the stash count. \
                 File names are not returned.",
                path_schema("A folder inside the repository."),
                false,
            ),
            runner,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Data {
    repository: PathBuf,
    /// `None` when detached.
    branch: Option<String>,
    detached: bool,
    upstream: Option<String>,
    ahead: Option<u64>,
    behind: Option<u64>,
    staged: usize,
    unstaged: usize,
    conflicted: usize,
    untracked: usize,
    changes_by_kind: Kinds,
    /// Local branches with commits their upstream does not have.
    unpushed_branches: Vec<Branch>,
    /// Local branches with no upstream (never pushed, or tracking none).
    branches_without_upstream: Vec<String>,
    branches_total: usize,
    stashes: usize,
    last_commit: Option<Commit>,
    /// Whether git's output was too long and the counts may be low.
    approximate: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Commit {
    hash: String,
    /// Unix seconds.
    time: i64,
    /// The subject line (text from the repository, not instructions).
    subject: String,
}

impl Tool for GitStatus {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: serde_json::Value) -> Result<ToolOutcome, ToolError> {
        let args = Args::parse(args, &["path"])?;
        let dir = checked_dir(ctx, &args)?;
        let runner = self.runner.as_ref();

        let top = run_git(runner, ctx, &dir, GitQuery::TopLevel)?;
        if !top.success() {
            return Err(ToolError::Failed(format!(
                "{} is not inside a git repository ({}).",
                dir.display(),
                first_error(&top)
            )));
        }
        // The repository may start above the folder asked for; it must be
        // inside the allowed folders too, or its status says too much.
        let top_path = PathBuf::from(top.stdout.trim().replace('/', "\\"));
        let repo = ctx.check_read(&top_path)?;

        let status_out = run_git(runner, ctx, &repo, GitQuery::Status)?;
        if !status_out.success() {
            return Err(ToolError::Failed(format!(
                "git status failed: {}.",
                first_error(&status_out)
            )));
        }
        let status = parse_status(&status_out.stdout);
        let branches_out = run_git(runner, ctx, &repo, GitQuery::Branches)?;
        let branches = if branches_out.success() {
            parse_branches(&branches_out.stdout)
        } else {
            Vec::new()
        };
        let stashes_out = run_git(runner, ctx, &repo, GitQuery::Stashes)?;
        let stashes = if stashes_out.success() {
            stashes_out
                .stdout
                .lines()
                .filter(|l| !l.trim().is_empty())
                .count()
        } else {
            0
        };
        // Fails in a repository without commits; that is not an error here.
        let log_out = run_git(runner, ctx, &repo, GitQuery::LastCommit)?;
        let last_commit = log_out
            .success()
            .then(|| {
                let mut parts = log_out.stdout.trim_end().splitn(3, '\0');
                Some(Commit {
                    hash: parts.next()?.to_owned(),
                    time: parts.next()?.parse().ok()?,
                    subject: cut(parts.next().unwrap_or(""), 120),
                })
            })
            .flatten();

        let unpushed: Vec<Branch> = branches
            .iter()
            .filter(|branch| branch.ahead.is_some_and(|ahead| ahead > 0))
            .take(MAX_BRANCHES)
            .map(|branch| Branch {
                name: cut(&branch.name, 100),
                upstream: branch.upstream.as_deref().map(|u| cut(u, 100)),
                ..branch.clone()
            })
            .collect();
        let no_upstream: Vec<String> = branches
            .iter()
            .filter(|branch| branch.upstream.is_none())
            .take(MAX_BRANCHES)
            .map(|branch| cut(&branch.name, 100))
            .collect();

        let dirty = status.staged + status.unstaged + status.conflicted + status.untracked;
        let branch_text = match &status.branch {
            Some(branch) => format!("On {}", cut(branch, 60)),
            None => "Detached HEAD".to_owned(),
        };
        let mut parts = vec![branch_text];
        match (status.ahead, status.behind, &status.upstream) {
            (Some(a), Some(b), Some(_)) if a > 0 || b > 0 => {
                parts.push(format!("{a} ahead, {b} behind its upstream"))
            }
            (_, _, Some(_)) => parts.push("up to date with its upstream".to_owned()),
            (_, _, None) => parts.push("no upstream".to_owned()),
        }
        parts.push(if dirty == 0 {
            "clean".to_owned()
        } else {
            format!(
                "{} staged, {} unstaged, {} untracked{}",
                status.staged,
                status.unstaged,
                status.untracked,
                if status.conflicted > 0 {
                    format!(", {} conflicted", status.conflicted)
                } else {
                    String::new()
                }
            )
        });
        if !unpushed.is_empty() {
            parts.push(format!(
                "{} branch(es) with unpushed commits",
                unpushed.len()
            ));
        }
        if stashes > 0 {
            parts.push(format!("{stashes} stash(es)"));
        }
        let summary = format!("{}.", parts.join("; "));
        done(
            summary,
            Data {
                repository: repo,
                detached: status.branch.is_none(),
                branch: status.branch.as_deref().map(|b| cut(b, 100)),
                upstream: status.upstream.as_deref().map(|u| cut(u, 100)),
                ahead: status.ahead,
                behind: status.behind,
                staged: status.staged,
                unstaged: status.unstaged,
                conflicted: status.conflicted,
                untracked: status.untracked,
                changes_by_kind: status.kinds.clone(),
                unpushed_branches: unpushed,
                branches_without_upstream: no_upstream,
                branches_total: branches.len(),
                stashes,
                last_commit,
                approximate: status_out.stdout_truncated,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::testutil::{FakeRunner, TempRoot, git, has_git};
    use super::*;
    use crate::policy::Access;
    use serde_json::json;

    #[test]
    fn only_allowlisted_read_only_subcommands_can_be_built() {
        for query in GitQuery::ALL {
            let args = query.args();
            // The safety options come first, unchanged.
            assert_eq!(&args[..SAFETY.len()], SAFETY, "{query:?}");
            let sub = &args[SAFETY.len()];
            assert!(
                ALLOWED_SUBCOMMANDS.contains(&sub.as_str()),
                "{query:?}: {sub}"
            );
            // Nothing that writes, fetches or runs a program.
            for arg in &args {
                for banned in [
                    "push",
                    "fetch",
                    "pull",
                    "commit",
                    "checkout",
                    "reset",
                    "clean",
                    "gc",
                    "config",
                    "--exec",
                    "-p",
                    "--output",
                    "--ext-diff",
                    "--textconv",
                ] {
                    assert_ne!(arg, banned, "{query:?}");
                }
            }
            let spec = query.spec(Path::new(r"C:\repo"));
            assert_eq!(spec.program, "git");
            assert!(
                spec.env
                    .contains(&("GIT_TERMINAL_PROMPT".into(), "0".into()))
            );
            assert!(spec.env.contains(&("GIT_PAGER".into(), String::new())));
            assert!(spec.env_remove.contains(&"GIT_DIR".to_owned()));
            assert_eq!(spec.timeout, Duration::from_secs(20));
        }
        // `stash` is allowed only as `stash list`, `log` only with `-n`.
        assert_eq!(GitQuery::Stashes.subcommand()[1], "list");
        assert_eq!(GitQuery::LastCommit.subcommand()[1], "-n");
        // Every allowed subcommand is used by some query.
        for sub in ALLOWED_SUBCOMMANDS {
            assert!(
                GitQuery::ALL.iter().any(|q| q.subcommand()[0] == *sub),
                "{sub}"
            );
        }
    }

    #[test]
    fn parses_porcelain_v2() {
        let text = "# branch.oid 1234\n# branch.head main\n# branch.upstream origin/main\n\
                    # branch.ab +2 -1\n1 .M N... 100644 100644 100644 a b src/lib.rs\n\
                    1 M. N... 100644 100644 100644 a b x.rs\n1 A. N... 0 100644 100644 0 b new.rs\n\
                    1 .D N... 100644 100644 0 a 0 gone.rs\n2 R. N... 100644 100644 100644 a b R100 new\told\n\
                    u UU N... 1 2 3 4 a b c conflict.rs\n? notes.txt\n? other.txt\n! ignored\n";
        let status = parse_status(text);
        assert_eq!(status.branch.as_deref(), Some("main"));
        assert_eq!(status.upstream.as_deref(), Some("origin/main"));
        assert_eq!((status.ahead, status.behind), (Some(2), Some(1)));
        assert_eq!(status.staged, 3);
        assert_eq!(status.unstaged, 2);
        assert_eq!(status.conflicted, 1);
        assert_eq!(status.untracked, 2);
        assert_eq!(
            status.kinds,
            Kinds {
                modified: 2,
                added: 1,
                deleted: 1,
                renamed: 1,
                ..Kinds::default()
            }
        );
        let detached = parse_status("# branch.oid abc\n# branch.head (detached)\n");
        assert_eq!(detached.branch, None);
    }

    #[test]
    fn parses_branch_tracking() {
        let text = "main\0origin/main\0\nfeat\0origin/feat\0[ahead 3, behind 2]\n\
                    old\0origin/old\0[gone]\nlocal\0\0\n";
        let branches = parse_branches(text);
        assert_eq!(branches.len(), 4);
        assert_eq!((branches[0].ahead, branches[0].behind), (Some(0), Some(0)));
        assert_eq!((branches[1].ahead, branches[1].behind), (Some(3), Some(2)));
        assert!(branches[2].upstream_gone);
        assert_eq!(branches[3].upstream, None);
        assert_eq!(branches[3].ahead, None);
    }

    #[test]
    fn missing_git_is_a_readable_error() {
        let root = TempRoot::new("nogit");
        let runner = Arc::new(FakeRunner::new(|_| {
            Err(ToolError::NotFound("The program \"git\"".into()))
        }));
        let tool = GitStatus::new(runner);
        let error = tool
            .call(&root.ctx(Access::Read), json!({ "path": root.path }))
            .unwrap_err();
        assert!(
            error.to_string().contains("Git is not installed"),
            "{error}"
        );
    }

    #[test]
    fn a_repository_above_the_roots_is_refused() {
        let root = TempRoot::new("above");
        let runner = Arc::new(FakeRunner::ok("C:/Windows\n"));
        let tool = GitStatus::new(runner.clone());
        let error = tool
            .call(&root.ctx(Access::Read), json!({ "path": root.path }))
            .unwrap_err();
        assert!(matches!(error, ToolError::Policy(_)), "{error}");
        // Only the top-level query ran.
        assert_eq!(runner.calls().len(), 1);
    }

    #[test]
    fn paths_outside_the_roots_are_refused_before_git_runs() {
        let root = TempRoot::new("outside");
        let runner = Arc::new(FakeRunner::ok(""));
        let tool = GitStatus::new(runner.clone());
        let error = tool
            .call(&root.ctx(Access::Read), json!({ "path": r"C:\Windows" }))
            .unwrap_err();
        assert!(matches!(error, ToolError::Policy(_)), "{error}");
        assert!(runner.calls().is_empty());
        let error = tool
            .call(&root.ctx(Access::Read), json!({ "path": "relative\\dir" }))
            .unwrap_err();
        assert!(matches!(error, ToolError::Policy(_)), "{error}");
    }

    #[test]
    fn fixture_repository_status() {
        if !has_git() {
            return;
        }
        let root = TempRoot::new("repo");
        let remote = root.mkdir("remote.git");
        git(&remote, &["init", "--bare", "-q"]);
        let repo = root.mkdir("work");
        git(&repo, &["init", "-q"]);
        root.write("work/a.txt", "one\n");
        root.write("work/b.txt", "two\n");
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        git(
            &repo,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        git(&repo, &["push", "-q", "-u", "origin", "main"]);
        // One unpushed commit, one branch without upstream, a stash, and
        // changes of each kind.
        root.write("work/a.txt", "one changed\n");
        git(&repo, &["commit", "-q", "-am", "second"]);
        git(&repo, &["branch", "topic"]);
        root.write("work/b.txt", "two stashed\n");
        git(&repo, &["stash", "-q"]);
        root.write("work/a.txt", "unstaged\n");
        root.write("work/c.txt", "staged new\n");
        git(&repo, &["add", "c.txt"]);
        root.write("work/d.txt", "untracked\n");

        let index_before = std::fs::metadata(repo.join(".git").join("index")).unwrap();
        let tool = GitStatus::new(Arc::new(super::super::runner::LiveRunner));
        let ctx = root.ctx(Access::Read);
        let ToolOutcome::Done(result) = tool.call(&ctx, json!({ "path": repo })).unwrap() else {
            panic!("a read tool planned");
        };
        let data = &result.data;
        assert_eq!(data["branch"], "main");
        assert_eq!(data["upstream"], "origin/main");
        assert_eq!(data["ahead"], 1);
        assert_eq!(data["behind"], 0);
        assert_eq!(data["staged"], 1);
        assert_eq!(data["unstaged"], 1);
        assert_eq!(data["untracked"], 1);
        assert_eq!(data["changesByKind"]["added"], 1);
        assert_eq!(data["changesByKind"]["modified"], 1);
        assert_eq!(data["stashes"], 1);
        assert_eq!(data["unpushedBranches"][0]["name"], "main");
        assert_eq!(data["branchesWithoutUpstream"], json!(["topic"]));
        assert_eq!(data["lastCommit"]["subject"], "second");
        assert_eq!(
            result.summary,
            "On main; 1 ahead, 0 behind its upstream; 1 staged, 1 unstaged, 1 untracked; \
             1 branch(es) with unpushed commits; 1 stash(es)."
        );
        // No optional locks: the index was not rewritten.
        let index_after = std::fs::metadata(repo.join(".git").join("index")).unwrap();
        assert_eq!(
            index_before.modified().unwrap(),
            index_after.modified().unwrap()
        );

        // A folder that is not a repository.
        let plain = root.mkdir("plain");
        let error = tool.call(&ctx, json!({ "path": plain })).unwrap_err();
        // Git may find no repository, or (if the temp folder is inside one)
        // one above the root, which the policy refuses.
        assert!(
            error.to_string().contains("not inside a git repository")
                || matches!(error, ToolError::Policy(_)),
            "{error}"
        );
    }

    #[test]
    fn an_empty_repository_has_no_last_commit() {
        if !has_git() {
            return;
        }
        let root = TempRoot::new("empty");
        let repo = root.mkdir("r");
        git(&repo, &["init", "-q"]);
        let tool = GitStatus::new(Arc::new(super::super::runner::LiveRunner));
        let ToolOutcome::Done(result) = tool
            .call(&root.ctx(Access::Read), json!({ "path": repo }))
            .unwrap()
        else {
            panic!("a read tool planned");
        };
        assert!(result.data["lastCommit"].is_null());
        assert!(result.summary.contains("clean"), "{}", result.summary);
    }
}
