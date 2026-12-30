// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Project manifests: which kinds of project a folder holds, reading a
//! manifest safely, and parsing the ones the tools understand.
//!
//! A manifest is read only after the policy allows it, when its content is
//! on this PC (never downloading a cloud file) and when it is at most
//! [`MAX_MANIFEST`] bytes. Its text is data from the project, never
//! instructions.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Serialize;

use crate::tool::ToolCtx;

/// Largest manifest read.
pub(super) const MAX_MANIFEST: u64 = 1024 * 1024;

/// A kind of project, found by its manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Kind {
    /// `Cargo.toml`
    Rust,
    /// `package.json`
    Node,
    /// `pyproject.toml`, `requirements.txt`
    Python,
    /// `*.csproj`, `*.sln`
    Dotnet,
    /// `go.mod`
    Go,
}

/// The kind a file name marks, if any.
pub(super) fn kind_of(file_name: &str) -> Option<Kind> {
    let lower = file_name.to_ascii_lowercase();
    match lower.as_str() {
        "cargo.toml" => Some(Kind::Rust),
        "package.json" => Some(Kind::Node),
        "pyproject.toml" | "requirements.txt" => Some(Kind::Python),
        "go.mod" => Some(Kind::Go),
        _ if lower.ends_with(".csproj") || lower.ends_with(".sln") => Some(Kind::Dotnet),
        _ => None,
    }
}

/// Lock files, by name.
pub(super) const LOCKFILES: &[&str] = &[
    "Cargo.lock",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "bun.lockb",
    "bun.lock",
    "poetry.lock",
    "uv.lock",
    "Pipfile.lock",
    "go.sum",
    "packages.lock.json",
];

/// The outcome of reading a manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Read {
    Text(String),
    Missing,
    /// Not read, with the reason.
    Skipped(String),
}

/// Reads `path` if the policy allows it, it is a local file and small.
pub(super) fn read_manifest(ctx: &ToolCtx, path: &Path) -> Read {
    let path = match ctx.check_read(path) {
        Ok(path) => path,
        Err(error) => return Read::Skipped(error.to_string()),
    };
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Read::Missing,
        Err(error) => return Read::Skipped(format!("it could not be read: {error}")),
    };
    if !meta.is_file() {
        return Read::Skipped("it is not a regular file".to_owned());
    }
    if meta.len() > MAX_MANIFEST {
        return Read::Skipped(format!("it is larger than {} KB", MAX_MANIFEST / 1024));
    }
    match crate::policy::content_is_local(&path) {
        Ok(true) => {}
        Ok(false) => {
            return Read::Skipped(
                "it is an online-only cloud file, which is never downloaded".to_owned(),
            );
        }
        Err(error) => return Read::Skipped(error.to_string()),
    }
    match std::fs::read(&path) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(text) => Read::Text(text.trim_start_matches('\u{feff}').to_owned()),
            Err(_) => Read::Skipped("it is not UTF-8 text".to_owned()),
        },
        Err(error) => Read::Skipped(format!("it could not be read: {error}")),
    }
}

/// Where a Rust dependency comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Source {
    Registry,
    Path,
    Git,
    /// `workspace = true`: the version is in the workspace root.
    Workspace,
}

/// One dependency of a `Cargo.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CargoDep {
    /// The crate's name on crates.io (`package = ...` when renamed).
    pub name: String,
    /// The version requirement, when given.
    pub req: Option<String>,
    pub source: Source,
    /// `dependencies`, `dev-dependencies`, `build-dependencies` or
    /// `workspace.dependencies`.
    pub table: &'static str,
}

/// What a `Cargo.toml` says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Cargo {
    pub name: Option<String>,
    pub version: Option<String>,
    pub workspace_members: Option<usize>,
    pub deps: Vec<CargoDep>,
}

fn dep_from(name: &str, item: &toml_edit::Item, table: &'static str) -> CargoDep {
    let get = |key: &str| item.get(key);
    let text = |key: &str| get(key).and_then(|v| v.as_str()).map(str::to_owned);
    let source = if get("workspace").and_then(|v| v.as_bool()) == Some(true) {
        Source::Workspace
    } else if get("path").is_some() {
        Source::Path
    } else if get("git").is_some() {
        Source::Git
    } else {
        Source::Registry
    };
    CargoDep {
        name: text("package").unwrap_or_else(|| name.to_owned()),
        req: item.as_str().map(str::to_owned).or_else(|| text("version")),
        source,
        table,
    }
}

fn deps_of(table: Option<&toml_edit::Item>, kind: &'static str, out: &mut Vec<CargoDep>) {
    if let Some(table) = table.and_then(|t| t.as_table_like()) {
        for (name, item) in table.iter() {
            out.push(dep_from(name, item, kind));
        }
    }
}

/// Parses a `Cargo.toml`; `Err` with a reason when it is not valid TOML.
pub(super) fn parse_cargo(text: &str) -> Result<Cargo, String> {
    let doc: toml_edit::DocumentMut = text
        .parse()
        .map_err(|error: toml_edit::TomlError| cut_error(&error.to_string()))?;
    let package = doc.get("package");
    let field = |key: &str| {
        package
            .and_then(|p| p.get(key))
            .and_then(|v| v.as_str())
            .map(str::to_owned)
    };
    let mut deps = Vec::new();
    for kind in ["dependencies", "dev-dependencies", "build-dependencies"] {
        deps_of(doc.get(kind), kind, &mut deps);
        if let Some(targets) = doc.get("target").and_then(|t| t.as_table_like()) {
            for (_, target) in targets.iter() {
                deps_of(target.get(kind), kind, &mut deps);
            }
        }
    }
    let workspace = doc.get("workspace");
    deps_of(
        workspace.and_then(|w| w.get("dependencies")),
        "workspace.dependencies",
        &mut deps,
    );
    Ok(Cargo {
        name: field("name"),
        version: field("version"),
        workspace_members: workspace
            .and_then(|w| w.get("members"))
            .and_then(|m| m.as_array())
            .map(|members| members.len()),
        deps,
    })
}

/// Locked versions from a `Cargo.lock`, by crate name (several versions of
/// one crate are all kept).
pub(super) fn parse_cargo_lock(text: &str) -> BTreeMap<String, Vec<String>> {
    let mut locked: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let Ok(doc) = text.parse::<toml_edit::DocumentMut>() else {
        return locked;
    };
    if let Some(packages) = doc.get("package").and_then(|p| p.as_array_of_tables()) {
        for package in packages.iter() {
            let name = package.get("name").and_then(|v| v.as_str());
            let version = package.get("version").and_then(|v| v.as_str());
            // Only crates from a registry; path crates have no source.
            let registry = package.get("source").and_then(|v| v.as_str()).is_some();
            if let (Some(name), Some(version), true) = (name, version, registry) {
                locked
                    .entry(name.to_owned())
                    .or_default()
                    .push(version.to_owned());
            }
        }
    }
    locked
}

/// What a `package.json` says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Package {
    pub name: Option<String>,
    pub version: Option<String>,
    /// Script name to command, sorted by name.
    pub scripts: Vec<(String, String)>,
    pub dependencies: usize,
    pub dev_dependencies: usize,
    pub peer_dependencies: usize,
    pub optional_dependencies: usize,
    pub package_manager: Option<String>,
    pub workspaces: bool,
}

/// Parses a `package.json`; `Err` with a reason when it is not valid JSON.
pub(super) fn parse_package(text: &str) -> Result<Package, String> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|error| cut_error(&error.to_string()))?;
    let text_of = |key: &str| value.get(key).and_then(|v| v.as_str()).map(str::to_owned);
    let count = |key: &str| {
        value
            .get(key)
            .and_then(|v| v.as_object())
            .map_or(0, serde_json::Map::len)
    };
    let scripts = value
        .get("scripts")
        .and_then(|v| v.as_object())
        .map(|scripts| {
            scripts
                .iter()
                .filter_map(|(name, command)| Some((name.clone(), command.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default();
    Ok(Package {
        name: text_of("name"),
        version: text_of("version"),
        scripts,
        dependencies: count("dependencies"),
        dev_dependencies: count("devDependencies"),
        peer_dependencies: count("peerDependencies"),
        optional_dependencies: count("optionalDependencies"),
        package_manager: text_of("packageManager"),
        workspaces: value.get("workspaces").is_some(),
    })
}

/// What a `pyproject.toml` says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct PyProject {
    pub name: Option<String>,
    pub version: Option<String>,
    pub dependencies: usize,
    pub optional_dependencies: usize,
    /// The build backend or tool (`poetry`, `hatchling`...), when known.
    pub build_backend: Option<String>,
}

pub(super) fn parse_pyproject(text: &str) -> Result<PyProject, String> {
    let doc: toml_edit::DocumentMut = text
        .parse()
        .map_err(|error: toml_edit::TomlError| cut_error(&error.to_string()))?;
    let project = doc.get("project");
    let poetry = doc.get("tool").and_then(|t| t.get("poetry"));
    let text_in = |item: Option<&toml_edit::Item>, key: &str| {
        item.and_then(|i| i.get(key))
            .and_then(|v| v.as_str())
            .map(str::to_owned)
    };
    let pep_deps = project
        .and_then(|p| p.get("dependencies"))
        .and_then(|d| d.as_array())
        .map_or(0, toml_edit::Array::len);
    let poetry_deps = poetry
        .and_then(|p| p.get("dependencies"))
        .and_then(|d| d.as_table_like())
        .map_or(0, |t| {
            t.iter().filter(|(name, _)| *name != "python").count()
        });
    let optional = project
        .and_then(|p| p.get("optional-dependencies"))
        .and_then(|d| d.as_table_like())
        .map_or(0, |groups| {
            groups
                .iter()
                .filter_map(|(_, deps)| deps.as_array().map(toml_edit::Array::len))
                .sum()
        });
    Ok(PyProject {
        name: text_in(project, "name").or_else(|| text_in(poetry, "name")),
        version: text_in(project, "version").or_else(|| text_in(poetry, "version")),
        dependencies: pep_deps + poetry_deps,
        optional_dependencies: optional,
        build_backend: text_in(doc.get("build-system"), "build-backend"),
    })
}

/// Requirement lines of a `requirements.txt` (no comments or options).
pub(super) fn count_requirements(text: &str) -> usize {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#') && !line.starts_with('-'))
        .count()
}

/// What a `go.mod` says: module, Go version, required modules.
pub(super) fn parse_go_mod(text: &str) -> (Option<String>, Option<String>, usize) {
    let mut module = None;
    let mut go = None;
    let mut requires = 0;
    let mut in_block = false;
    for line in text.lines() {
        let line = line.split("//").next().unwrap_or("").trim();
        if in_block {
            if line == ")" {
                in_block = false;
            } else if !line.is_empty() {
                requires += 1;
            }
        } else if let Some(rest) = line.strip_prefix("module ") {
            module = Some(rest.trim().to_owned());
        } else if let Some(rest) = line.strip_prefix("go ") {
            go = Some(rest.trim().to_owned());
        } else if line == "require (" {
            in_block = true;
        } else if line.starts_with("require ") {
            requires += 1;
        }
    }
    (module, go, requires)
}

/// `<PackageReference` count and target frameworks of a `.csproj`.
pub(super) fn parse_csproj(text: &str) -> (usize, Option<String>) {
    let packages = text.matches("<PackageReference").count();
    let framework = ["<TargetFramework>", "<TargetFrameworks>"]
        .iter()
        .find_map(|tag| {
            let start = text.find(tag)? + tag.len();
            let end = text[start..].find('<')? + start;
            Some(text[start..end].trim().to_owned())
        });
    (packages, framework)
}

fn cut_error(error: &str) -> String {
    super::cut(error.lines().next().unwrap_or("not valid"), 160)
}

#[cfg(test)]
mod tests {
    use super::super::testutil::TempRoot;
    use super::*;
    use crate::policy::Access;

    #[test]
    fn kinds_by_file_name() {
        assert_eq!(kind_of("Cargo.toml"), Some(Kind::Rust));
        assert_eq!(kind_of("package.json"), Some(Kind::Node));
        assert_eq!(kind_of("requirements.txt"), Some(Kind::Python));
        assert_eq!(kind_of("App.CSPROJ"), Some(Kind::Dotnet));
        assert_eq!(kind_of("Thing.sln"), Some(Kind::Dotnet));
        assert_eq!(kind_of("go.mod"), Some(Kind::Go));
        assert_eq!(kind_of("README.md"), None);
    }

    #[test]
    fn cargo_dependencies_of_every_table() {
        let cargo = parse_cargo(
            r#"
[package]
name = "demo"
version = "0.3.1"

[dependencies]
serde = "1"
tokio = { version = "1.40", features = ["full"] }
local = { path = "../local" }
fromgit = { git = "https://example.invalid/x" }
renamed = { package = "real-name", version = "2" }
shared = { workspace = true }

[dev-dependencies]
tempfile = "3"

[target.'cfg(windows)'.dependencies]
winreg = "0.56"

[build-dependencies]
cc = "1"
"#,
        )
        .unwrap();
        assert_eq!(cargo.name.as_deref(), Some("demo"));
        assert_eq!(cargo.version.as_deref(), Some("0.3.1"));
        let find = |name: &str| cargo.deps.iter().find(|d| d.name == name).unwrap().clone();
        assert_eq!(find("serde").req.as_deref(), Some("1"));
        assert_eq!(find("tokio").req.as_deref(), Some("1.40"));
        assert_eq!(find("local").source, Source::Path);
        assert_eq!(find("fromgit").source, Source::Git);
        assert_eq!(find("real-name").req.as_deref(), Some("2"));
        assert_eq!(find("shared").source, Source::Workspace);
        assert_eq!(find("tempfile").table, "dev-dependencies");
        assert_eq!(find("winreg").table, "dependencies");
        assert_eq!(find("cc").table, "build-dependencies");
        assert_eq!(cargo.deps.len(), 9);
        assert!(parse_cargo("not [toml").is_err());
    }

    #[test]
    fn cargo_workspace_and_lock() {
        let cargo = parse_cargo(
            "[workspace]\nmembers = [\"a\", \"b\"]\n[workspace.dependencies]\nserde = \"1\"\n",
        )
        .unwrap();
        assert_eq!(cargo.workspace_members, Some(2));
        assert_eq!(cargo.deps[0].table, "workspace.dependencies");
        let lock = parse_cargo_lock(
            "version = 4\n[[package]]\nname = \"serde\"\nversion = \"1.0.200\"\n\
             source = \"registry+https://github.com/rust-lang/crates.io-index\"\n\
             [[package]]\nname = \"demo\"\nversion = \"0.1.0\"\n",
        );
        assert_eq!(lock["serde"], ["1.0.200"]);
        assert!(!lock.contains_key("demo"));
    }

    #[test]
    fn package_json() {
        let package = parse_package(
            r#"{"name":"web","version":"1.2.3","scripts":{"test":"vitest","build":"vite build"},
               "dependencies":{"react":"^19"},"devDependencies":{"vite":"^6","vitest":"^3"},
               "packageManager":"pnpm@9"}"#,
        )
        .unwrap();
        assert_eq!(package.name.as_deref(), Some("web"));
        assert_eq!(
            package.scripts[0],
            ("build".to_owned(), "vite build".to_owned())
        );
        assert_eq!((package.dependencies, package.dev_dependencies), (1, 2));
        assert_eq!(package.package_manager.as_deref(), Some("pnpm@9"));
        assert!(parse_package("{ nope").is_err());
    }

    #[test]
    fn python_go_and_dotnet() {
        let py = parse_pyproject(
            "[project]\nname = \"tool\"\nversion = \"0.1\"\ndependencies = [\"requests\", \"rich\"]\n\
             [project.optional-dependencies]\ndev = [\"pytest\"]\n\
             [build-system]\nbuild-backend = \"hatchling.build\"\n",
        )
        .unwrap();
        assert_eq!((py.dependencies, py.optional_dependencies), (2, 1));
        assert_eq!(py.build_backend.as_deref(), Some("hatchling.build"));
        let poetry = parse_pyproject(
            "[tool.poetry]\nname = \"p\"\nversion = \"1\"\n[tool.poetry.dependencies]\npython = \"^3.12\"\nhttpx = \"*\"\n",
        )
        .unwrap();
        assert_eq!(
            (poetry.name.as_deref(), poetry.dependencies),
            (Some("p"), 1)
        );
        assert_eq!(
            count_requirements("# c\nrequests==2\n\n-r other.txt\nrich\n"),
            2
        );
        let (module, go, requires) = parse_go_mod(
            "module example.com/x\n\ngo 1.23\n\nrequire (\n\ta v1\n\tb v2 // indirect\n)\nrequire c v3\n",
        );
        assert_eq!(module.as_deref(), Some("example.com/x"));
        assert_eq!(go.as_deref(), Some("1.23"));
        assert_eq!(requires, 3);
        let (packages, framework) = parse_csproj(
            "<Project><PropertyGroup><TargetFramework>net9.0</TargetFramework></PropertyGroup>\
             <ItemGroup><PackageReference Include=\"A\" /><PackageReference Include=\"B\" /></ItemGroup></Project>",
        );
        assert_eq!((packages, framework.as_deref()), (2, Some("net9.0")));
    }

    #[test]
    fn reading_respects_policy_size_and_kind() {
        let root = TempRoot::new("manifest");
        let ctx = root.ctx(Access::Read);
        let small = root.write("p/package.json", "{}");
        assert_eq!(read_manifest(&ctx, &small), Read::Text("{}".into()));
        assert_eq!(
            read_manifest(&ctx, &root.join("p/none.json")),
            Read::Missing
        );
        let big = root.write("p/big.json", &"x".repeat(MAX_MANIFEST as usize + 1));
        assert!(matches!(read_manifest(&ctx, &big), Read::Skipped(r) if r.contains("larger")));
        let dir = root.mkdir("p/dir.json");
        assert!(matches!(read_manifest(&ctx, &dir), Read::Skipped(_)));
        assert!(matches!(
            read_manifest(&ctx, Path::new(r"C:\Windows\win.ini")),
            Read::Skipped(_)
        ));
        let bom = root.write("p/bom.json", "\u{feff}{\"a\":1}");
        assert_eq!(read_manifest(&ctx, &bom), Read::Text("{\"a\":1}".into()));
    }
}
