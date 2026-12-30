// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! `projects_outdated`: newer versions of a project's dependencies, from
//! read-only lookups (ADR-016).
//!
//! - npm: `npm outdated --json` in the project (it reads the registry and
//!   `node_modules`; it installs nothing).
//! - Rust: each crates.io dependency of `Cargo.toml` looked up in the
//!   crates.io sparse index, at most 4 at a time, 10 s each. Only crate
//!   names are sent; the User-Agent names the app, nothing about the user.
//!
//! Nothing is installed or changed.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;

use super::args::Args;
use super::manifest::{self, Read, Source};
use super::runner::{CommandRunner, CommandSpec};
use super::{checked_dir, cut, done, path_schema, read_spec, take_within};
use crate::error::ToolError;
use crate::tool::{Tool, ToolCtx, ToolOutcome, ToolSpec};

/// The crates.io sparse index.
pub const CRATES_INDEX: &str = "https://index.crates.io";
/// Most crates looked up in one call.
const MAX_CRATES: usize = 100;
/// Lookups at the same time.
const CONCURRENCY: usize = 4;
/// Each lookup stops after this long.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);
/// `npm outdated` stops after this long.
const NPM_TIMEOUT: Duration = Duration::from_secs(60);
/// Most bytes of `npm outdated` output read.
const NPM_MAX_OUTPUT: usize = 1024 * 1024;
/// Bytes of JSON for each of the two lists.
const LIST_BUDGET: usize = 6 * 1024;

/// The npm program: a batch file on Windows.
fn npm_program() -> &'static str {
    if cfg!(windows) { "npm.cmd" } else { "npm" }
}

fn user_agent() -> String {
    format!(
        "windows-all-in-one-utility/{} (dependency version check)",
        env!("CARGO_PKG_VERSION")
    )
}

/// The sparse index path of a crate (`se/rd/serde`, `3/s/syn`).
pub(super) fn index_path(name: &str) -> Option<String> {
    let valid = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !valid {
        return None;
    }
    let name = name.to_ascii_lowercase();
    Some(match name.len() {
        1 => format!("1/{name}"),
        2 => format!("2/{name}"),
        3 => format!("3/{}/{name}", &name[..1]),
        _ => format!("{}/{}/{name}", &name[..2], &name[2..4]),
    })
}

/// The newest version in an index file: the highest stable version not
/// yanked, else the highest pre-release not yanked.
pub(super) fn newest_in_index(text: &str) -> Option<semver::Version> {
    let versions: Vec<semver::Version> = text
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|entry| entry.get("yanked").and_then(|y| y.as_bool()) != Some(true))
        .filter_map(|entry| semver::Version::parse(entry.get("vers")?.as_str()?).ok())
        .collect();
    versions
        .iter()
        .filter(|v| v.pre.is_empty())
        .max()
        .or_else(|| versions.iter().max())
        .cloned()
}

/// `projects_outdated`.
pub struct Outdated {
    spec: ToolSpec,
    runner: Arc<dyn CommandRunner>,
    index: String,
}

impl Outdated {
    /// The tool, starting npm through `runner` and reading the sparse index
    /// at `index` ([`CRATES_INDEX`], or a local server in tests).
    pub fn new(runner: Arc<dyn CommandRunner>, index: &str) -> Self {
        Self {
            spec: read_spec(
                "projects_outdated",
                "Outdated dependencies",
                "Newer versions of the dependencies of the project at `path`: for npm \
                 projects `npm outdated` (current, wanted, latest), for Rust projects the \
                 newest version on crates.io of each crates.io dependency (at most 100) \
                 against its requirement and the Cargo.lock version. Uses the network for \
                 read-only lookups; installs nothing.",
                path_schema("The project folder."),
                true,
            ),
            runner,
            index: index.trim_end_matches('/').to_owned(),
        }
    }
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct NpmPackage {
    name: String,
    current: Option<String>,
    wanted: Option<String>,
    latest: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct NpmReport {
    /// Packages with a newer version.
    outdated: Vec<NpmPackage>,
    outdated_total: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Crate {
    name: String,
    requirement: String,
    /// The highest version of it in Cargo.lock, when there is one.
    locked: Option<String>,
    /// The newest version on crates.io; null when the lookup failed.
    newest: Option<String>,
    /// The requirement allows the newest version.
    newest_allowed: Option<bool>,
    /// A newer version than the locked one (or than the requirement
    /// allows, without a lock file).
    outdated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct CargoReport {
    /// Outdated crates first, then failed lookups, then the rest.
    crates: Vec<Crate>,
    checked: usize,
    outdated_total: usize,
    /// Path, git and workspace dependencies, which have no crates.io version.
    not_on_registry: usize,
    /// Dependencies over the 100 checked.
    not_checked: usize,
    lockfile: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Data {
    path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    npm: Option<NpmReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cargo: Option<CargoReport>,
    truncated: bool,
}

impl Outdated {
    fn npm(&self, ctx: &ToolCtx, dir: &Path) -> Result<NpmReport, ToolError> {
        let spec = CommandSpec {
            program: npm_program().to_owned(),
            args: vec!["outdated".into(), "--json".into()],
            cwd: dir.to_path_buf(),
            env: vec![
                ("NO_UPDATE_NOTIFIER".into(), "1".into()),
                ("NPM_CONFIG_UPDATE_NOTIFIER".into(), "false".into()),
                ("NPM_CONFIG_FUND".into(), "false".into()),
            ],
            env_remove: Vec::new(),
            timeout: NPM_TIMEOUT,
            max_output: NPM_MAX_OUTPUT,
        };
        let output = match self.runner.run(ctx, &spec) {
            Ok(output) => output,
            Err(ToolError::NotFound(_)) => {
                return Ok(NpmReport {
                    error: Some("npm is not installed or not on PATH.".into()),
                    ..NpmReport::default()
                });
            }
            Err(error) => return Err(error),
        };
        if output.timed_out {
            return Ok(NpmReport {
                error: Some(format!(
                    "npm outdated took longer than {} seconds and was stopped.",
                    NPM_TIMEOUT.as_secs()
                )),
                ..NpmReport::default()
            });
        }
        // Exit code 1 only means "something is outdated".
        let text = output.stdout.trim();
        let parsed: Option<serde_json::Map<String, serde_json::Value>> = if text.is_empty() {
            Some(serde_json::Map::new())
        } else {
            serde_json::from_str(text).ok()
        };
        let Some(map) = parsed.filter(|_| !output.stdout_truncated) else {
            let reason = output
                .stderr
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("its output was not JSON");
            return Ok(NpmReport {
                error: Some(format!("npm outdated failed: {}", cut(reason, 200))),
                ..NpmReport::default()
            });
        };
        if map.contains_key("error") {
            let summary = map["error"]
                .get("summary")
                .and_then(|s| s.as_str())
                .unwrap_or("unknown error");
            return Ok(NpmReport {
                error: Some(format!("npm outdated failed: {}", cut(summary, 200))),
                ..NpmReport::default()
            });
        }
        let mut packages: Vec<NpmPackage> = map
            .iter()
            .map(|(name, info)| {
                // Workspaces give a list per package; the first is enough.
                let info = info.as_array().and_then(|a| a.first()).unwrap_or(info);
                let text = |key: &str| info.get(key).and_then(|v| v.as_str()).map(|s| cut(s, 40));
                NpmPackage {
                    name: cut(name, 100),
                    current: text("current"),
                    wanted: text("wanted"),
                    latest: text("latest"),
                    kind: text("type"),
                }
            })
            .collect();
        packages.sort_by(|a, b| a.name.cmp(&b.name));
        let total = packages.len();
        Ok(NpmReport {
            outdated: take_within(packages, usize::MAX, LIST_BUDGET),
            outdated_total: total,
            error: None,
        })
    }

    fn cargo(&self, ctx: &ToolCtx, dir: &Path, text: &str) -> Result<CargoReport, ToolError> {
        let cargo = match manifest::parse_cargo(text) {
            Ok(cargo) => cargo,
            Err(error) => {
                return Ok(CargoReport {
                    error: Some(format!("Cargo.toml is not valid: {error}")),
                    ..CargoReport::default()
                });
            }
        };
        let (lockfile, locked) = match manifest::read_manifest(ctx, &dir.join("Cargo.lock")) {
            Read::Text(text) => (true, manifest::parse_cargo_lock(&text)),
            _ => (false, BTreeMap::new()),
        };
        let mut wanted: Vec<(String, String)> = Vec::new();
        let mut not_on_registry = 0;
        for dep in &cargo.deps {
            match (&dep.source, &dep.req) {
                (Source::Registry, Some(req)) if index_path(&dep.name).is_some() => {
                    if !wanted.iter().any(|(name, _)| name == &dep.name) {
                        wanted.push((dep.name.clone(), req.clone()));
                    }
                }
                _ => not_on_registry += 1,
            }
        }
        let not_checked = wanted.len().saturating_sub(MAX_CRATES);
        wanted.truncate(MAX_CRATES);
        let newest = self.lookup(ctx, wanted.iter().map(|(name, _)| name.clone()).collect())?;

        let mut crates: Vec<Crate> = wanted
            .iter()
            .map(|(name, req)| {
                let locked_version = locked.get(name).and_then(|versions| {
                    versions
                        .iter()
                        .filter_map(|v| semver::Version::parse(v).ok())
                        .max()
                });
                let found = newest
                    .get(name)
                    .cloned()
                    .unwrap_or_else(|| Err("the lookup did not run".to_owned()));
                let parsed_req = semver::VersionReq::parse(req).ok();
                match found {
                    Ok(newest) => {
                        let allowed = parsed_req.as_ref().map(|r| r.matches(&newest));
                        let outdated = match &locked_version {
                            Some(locked) => &newest > locked,
                            None => allowed == Some(false),
                        };
                        Crate {
                            name: cut(name, 64),
                            requirement: cut(req, 40),
                            locked: locked_version.map(|v| v.to_string()),
                            newest: Some(newest.to_string()),
                            newest_allowed: allowed,
                            outdated,
                            error: None,
                        }
                    }
                    Err(error) => Crate {
                        name: cut(name, 64),
                        requirement: cut(req, 40),
                        locked: locked_version.map(|v| v.to_string()),
                        newest: None,
                        newest_allowed: None,
                        outdated: false,
                        error: Some(cut(&error, 120)),
                    },
                }
            })
            .collect();
        crates.sort_by_key(|c| (!c.outdated, c.error.is_none(), c.name.clone()));
        let outdated_total = crates.iter().filter(|c| c.outdated).count();
        let checked = crates.len();
        Ok(CargoReport {
            crates: take_within(crates, usize::MAX, LIST_BUDGET),
            checked,
            outdated_total,
            not_on_registry,
            not_checked,
            lockfile,
            error: None,
        })
    }

    /// Looks `names` up in the index, [`CONCURRENCY`] at a time, on threads
    /// of their own (the blocking HTTP client must not run on an async
    /// runtime's thread).
    #[allow(clippy::type_complexity)]
    fn lookup(
        &self,
        ctx: &ToolCtx,
        names: Vec<String>,
    ) -> Result<BTreeMap<String, Result<semver::Version, String>>, ToolError> {
        if names.is_empty() {
            return Ok(BTreeMap::new());
        }
        let queue = Mutex::new(names.into_iter().collect::<VecDeque<String>>());
        let results = Mutex::new(BTreeMap::new());
        let index = self.index.as_str();
        let built = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let client = reqwest::blocking::Client::builder()
                        .user_agent(user_agent())
                        .timeout(LOOKUP_TIMEOUT)
                        .connect_timeout(LOOKUP_TIMEOUT)
                        .build()
                        .map_err(|error| format!("The HTTP client could not start: {error}"))?;
                    std::thread::scope(|workers| {
                        for _ in 0..CONCURRENCY {
                            workers.spawn(|| {
                                loop {
                                    if ctx.is_cancelled() {
                                        return;
                                    }
                                    let Some(name) =
                                        queue.lock().ok().and_then(|mut q| q.pop_front())
                                    else {
                                        return;
                                    };
                                    let result = fetch(&client, index, &name);
                                    if let Ok(mut results) = results.lock() {
                                        results.insert(name, result);
                                    }
                                }
                            });
                        }
                    });
                    Ok::<(), String>(())
                })
                .join()
                .unwrap_or_else(|_| Err("The lookups failed.".to_owned()))
        });
        ctx.check_cancelled()?;
        built.map_err(ToolError::Failed)?;
        Ok(results.into_inner().unwrap_or_default())
    }
}

/// The newest version of `name` from the index.
fn fetch(
    client: &reqwest::blocking::Client,
    index: &str,
    name: &str,
) -> Result<semver::Version, String> {
    let path = index_path(name).ok_or("not a valid crate name")?;
    let response = client
        .get(format!("{index}/{path}"))
        .send()
        .map_err(|error| {
            if error.is_timeout() {
                "the lookup timed out".to_owned()
            } else {
                "crates.io could not be reached".to_owned()
            }
        })?;
    match response.status().as_u16() {
        200 => {}
        404 | 410 | 451 => return Err("not found on crates.io".to_owned()),
        code => return Err(format!("crates.io answered {code}")),
    }
    let text = response
        .text()
        .map_err(|_| "the answer could not be read".to_owned())?;
    newest_in_index(&text).ok_or_else(|| "no usable version on crates.io".to_owned())
}

impl Tool for Outdated {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: serde_json::Value) -> Result<ToolOutcome, ToolError> {
        let args = Args::parse(args, &["path"])?;
        let dir = checked_dir(ctx, &args)?;
        let npm = match manifest::read_manifest(ctx, &dir.join("package.json")) {
            Read::Text(_) => Some(self.npm(ctx, &dir)?),
            Read::Missing => None,
            Read::Skipped(reason) => Some(NpmReport {
                error: Some(format!("package.json was not read: {}", cut(&reason, 160))),
                ..NpmReport::default()
            }),
        };
        ctx.check_cancelled()?;
        let cargo = match manifest::read_manifest(ctx, &dir.join("Cargo.toml")) {
            Read::Text(text) => Some(self.cargo(ctx, &dir, &text)?),
            Read::Missing => None,
            Read::Skipped(reason) => Some(CargoReport {
                error: Some(format!("Cargo.toml was not read: {}", cut(&reason, 160))),
                ..CargoReport::default()
            }),
        };
        if npm.is_none() && cargo.is_none() {
            return Err(ToolError::Failed(format!(
                "{} has no package.json or Cargo.toml; only npm and Rust projects can be checked.",
                dir.display()
            )));
        }
        let mut parts = Vec::new();
        if let Some(npm) = &npm {
            parts.push(match &npm.error {
                Some(error) => error.clone(),
                None => format!("npm: {} outdated", npm.outdated_total),
            });
        }
        if let Some(cargo) = &cargo {
            parts.push(match &cargo.error {
                Some(error) => error.clone(),
                None => {
                    let failed = cargo.crates.iter().filter(|c| c.error.is_some()).count();
                    let mut text = format!(
                        "Rust: {} of {} crates have newer versions",
                        cargo.outdated_total, cargo.checked
                    );
                    if failed > 0 {
                        text.push_str(&format!(" ({failed} lookups failed)"));
                    }
                    text
                }
            });
        }
        let truncated = npm
            .as_ref()
            .is_some_and(|n| n.outdated.len() < n.outdated_total)
            || cargo
                .as_ref()
                .is_some_and(|c| c.crates.len() < c.checked || c.not_checked > 0);
        let summary = format!("{}.", parts.join("; ").trim_end_matches('.'));
        done(
            summary,
            Data {
                path: dir,
                npm,
                cargo,
                truncated,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::testutil::{FakeRunner, TempRoot, output};
    use super::*;
    use crate::policy::Access;
    use serde_json::json;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    /// A local stand-in for the sparse index: answers `files` by path,
    /// 404 otherwise. Returns its base URL.
    fn index_server(files: Vec<(&'static str, String)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let files = Arc::new(files);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let files = files.clone();
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let path = line.split_whitespace().nth(1).unwrap_or("").to_owned();
                    let mut agent = String::new();
                    loop {
                        let mut header = String::new();
                        reader.read_line(&mut header).unwrap();
                        if header.to_ascii_lowercase().starts_with("user-agent:") {
                            agent = header.clone();
                        }
                        if header.trim().is_empty() {
                            break;
                        }
                    }
                    let mut stream = stream;
                    let found = files.iter().find(|(p, _)| path == format!("/{p}"));
                    let (status, body) = match found {
                        Some((_, body)) if agent.contains("windows-all-in-one-utility/") => {
                            ("200 OK", body.clone())
                        }
                        Some(_) => ("403 Forbidden", String::new()),
                        None => ("404 Not Found", String::new()),
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                });
            }
        });
        base
    }

    fn versions(list: &[(&str, bool)]) -> String {
        list.iter()
            .map(|(v, yanked)| json!({ "name": "x", "vers": v, "yanked": yanked }).to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn index_paths_follow_the_sparse_layout() {
        assert_eq!(index_path("a").unwrap(), "1/a");
        assert_eq!(index_path("cc").unwrap(), "2/cc");
        assert_eq!(index_path("syn").unwrap(), "3/s/syn");
        assert_eq!(index_path("Serde").unwrap(), "se/rd/serde");
        assert_eq!(index_path("serde_json").unwrap(), "se/rd/serde_json");
        for bad in ["", "../etc", "a/b", "x?y=1", &"a".repeat(65)] {
            assert!(index_path(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn newest_skips_yanked_and_prereleases() {
        let text = versions(&[
            ("1.0.0", false),
            ("1.2.0", false),
            ("1.3.0", true),
            ("2.0.0-rc.1", false),
        ]);
        assert_eq!(newest_in_index(&text).unwrap().to_string(), "1.2.0");
        let only_pre = versions(&[("0.1.0-alpha", false)]);
        assert_eq!(
            newest_in_index(&only_pre).unwrap().to_string(),
            "0.1.0-alpha"
        );
        assert!(newest_in_index("").is_none());
    }

    #[test]
    fn rust_dependencies_against_a_mock_index() {
        let base = index_server(vec![
            (
                "se/rd/serde",
                versions(&[("1.0.100", false), ("1.0.228", false)]),
            ),
            (
                "an/yh/anyhow",
                versions(&[("1.0.0", false), ("2.0.0", false)]),
            ),
            ("3/l/log", versions(&[("0.4.22", false)])),
        ]);
        let root = TempRoot::new("outdated");
        root.write(
            "p/Cargo.toml",
            "[package]\nname = \"p\"\nversion = \"0.1.0\"\n[dependencies]\nserde = \"1\"\nanyhow = \"1\"\nlog = \"0.4\"\nmissing-crate = \"1\"\nlocal = { path = \"../l\" }\n",
        );
        root.write(
            "p/Cargo.lock",
            "version = 4\n[[package]]\nname = \"serde\"\nversion = \"1.0.100\"\nsource = \"registry+x\"\n\
             [[package]]\nname = \"log\"\nversion = \"0.4.22\"\nsource = \"registry+x\"\n",
        );
        let runner = Arc::new(FakeRunner::ok(""));
        let tool = Outdated::new(runner.clone(), &base);
        let ToolOutcome::Done(result) = tool
            .call(&root.ctx(Access::Read), json!({ "path": root.join("p") }))
            .unwrap()
        else {
            panic!("a read tool planned");
        };
        let cargo = &result.data["cargo"];
        assert_eq!(cargo["checked"], 4);
        assert_eq!(cargo["notOnRegistry"], 1);
        assert_eq!(cargo["lockfile"], true);
        let crates = cargo["crates"].as_array().unwrap();
        let get = |name: &str| crates.iter().find(|c| c["name"] == name).unwrap();
        // Locked older than newest: outdated, and the requirement allows it.
        assert_eq!(get("serde")["outdated"], true);
        assert_eq!(get("serde")["locked"], "1.0.100");
        assert_eq!(get("serde")["newestAllowed"], true);
        // No lock entry: outdated because "1" does not allow 2.0.0.
        assert_eq!(get("anyhow")["outdated"], true);
        assert_eq!(get("anyhow")["newestAllowed"], false);
        assert_eq!(get("log")["outdated"], false);
        assert_eq!(get("missing-crate")["error"], "not found on crates.io");
        // Outdated first.
        assert_eq!(crates[0]["outdated"], true);
        assert_eq!(
            result.summary,
            "Rust: 2 of 4 crates have newer versions (1 lookups failed)."
        );
        // No npm project, so npm never ran.
        assert!(runner.calls().is_empty());
        assert!(result.data.get("npm").is_none());
    }

    #[test]
    fn npm_outdated_is_parsed_and_run_read_only() {
        let root = TempRoot::new("npm");
        root.write("w/package.json", r#"{"name":"w"}"#);
        let runner = Arc::new(FakeRunner::new(|_| {
            Ok(output(
                1,
                r#"{"react":{"current":"18.2.0","wanted":"18.3.1","latest":"19.1.0","dependent":"w","type":"dependencies"},
                    "vite":[{"current":"5.0.0","wanted":"5.4.0","latest":"6.0.0","type":"devDependencies"}]}"#,
            ))
        }));
        let tool = Outdated::new(runner.clone(), "http://127.0.0.1:1");
        let ToolOutcome::Done(result) = tool
            .call(&root.ctx(Access::Read), json!({ "path": root.join("w") }))
            .unwrap()
        else {
            panic!("a read tool planned");
        };
        let calls = runner.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].program, npm_program());
        assert_eq!(calls[0].args, ["outdated", "--json"]);
        assert_eq!(calls[0].timeout, NPM_TIMEOUT);
        assert_eq!(calls[0].cwd, root.join("w"));
        let npm = &result.data["npm"];
        assert_eq!(npm["outdatedTotal"], 2);
        assert_eq!(npm["outdated"][0]["name"], "react");
        assert_eq!(npm["outdated"][0]["latest"], "19.1.0");
        assert_eq!(npm["outdated"][1]["type"], "devDependencies");
        assert_eq!(result.summary, "npm: 2 outdated.");
    }

    #[test]
    fn npm_missing_or_failing_is_reported() {
        let root = TempRoot::new("npmfail");
        root.write("w/package.json", "{}");
        let missing = Outdated::new(
            Arc::new(FakeRunner::new(|_| Err(ToolError::NotFound("npm".into())))),
            "http://127.0.0.1:1",
        );
        let ToolOutcome::Done(result) = missing
            .call(&root.ctx(Access::Read), json!({ "path": root.join("w") }))
            .unwrap()
        else {
            panic!();
        };
        assert_eq!(result.summary, "npm is not installed or not on PATH.");
        let failing = Outdated::new(
            Arc::new(FakeRunner::new(|_| {
                Ok(output(
                    1,
                    r#"{"error":{"code":"E404","summary":"Not found"}}"#,
                ))
            })),
            "http://127.0.0.1:1",
        );
        let ToolOutcome::Done(result) = failing
            .call(&root.ctx(Access::Read), json!({ "path": root.join("w") }))
            .unwrap()
        else {
            panic!();
        };
        assert_eq!(result.summary, "npm outdated failed: Not found.");
    }

    #[test]
    fn a_folder_without_manifests_is_refused() {
        let root = TempRoot::new("nomani");
        root.mkdir("e");
        let tool = Outdated::new(Arc::new(FakeRunner::ok("")), "http://127.0.0.1:1");
        let error = tool
            .call(&root.ctx(Access::Read), json!({ "path": root.join("e") }))
            .unwrap_err();
        assert!(error.to_string().contains("no package.json or Cargo.toml"));
        let error = tool
            .call(&root.ctx(Access::Read), json!({ "path": r"C:\Windows" }))
            .unwrap_err();
        assert!(matches!(error, ToolError::Policy(_)));
    }

    /// Looks up two real crates on crates.io. Network: run on purpose only.
    #[test]
    #[ignore = "uses the network (crates.io)"]
    fn live_crates_io_lookup() {
        let root = TempRoot::new("live");
        root.write(
            "p/Cargo.toml",
            "[package]\nname = \"p\"\nversion = \"0.1.0\"\n[dependencies]\nserde = \"1\"\nsyn = \"1\"\n",
        );
        let tool = Outdated::new(Arc::new(FakeRunner::ok("")), CRATES_INDEX);
        let ToolOutcome::Done(result) = tool
            .call(&root.ctx(Access::Read), json!({ "path": root.join("p") }))
            .unwrap()
        else {
            panic!();
        };
        let crates = result.data["cargo"]["crates"].as_array().unwrap();
        assert!(crates.iter().all(|c| c["newest"].is_string()), "{crates:?}");
    }
}
