// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Finding the program a runner really starts (ADR-012 "As built").
//!
//! `.cmd`/`.bat` launchers are never started: `cmd.exe` would parse the
//! arguments again. An npm launcher (`cmd-shim`) is resolved to what it
//! runs instead:
//!
//! - a native program: `"%dp0%\node_modules\@opencode\cli\bin\opencode.exe" %*`;
//! - a script for Node: `"%_prog%" "%dp0%\node_modules\pkg\bin\cli.js" %*`,
//!   run with `node.exe` from the launcher's folder when there is one, else
//!   `node.exe` from `PATH`.
//!
//! The target (the program, or the script) is accepted only if it exists
//! and resolves inside the launcher's own folder: a launcher can't point
//! the app at a program somewhere else.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

/// A program to start, with the arguments that go before the runner's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    /// An absolute path to an `.exe`.
    pub program: PathBuf,
    /// Arguments before the runner's (the script, for Node).
    pub prefix_args: Vec<OsString>,
}

impl Launch {
    /// The program itself, with no prefix.
    pub fn direct(program: PathBuf) -> Self {
        Self {
            program,
            prefix_args: Vec::new(),
        }
    }

    /// `prefix_args` followed by `args`.
    pub fn args(&self, args: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
        self.prefix_args.iter().cloned().chain(args).collect()
    }
}

fn extension(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// The `"%dp0%\..."` / `"%~dp0\..."` paths quoted in a launcher's text, as
/// paths relative to the launcher's folder, in order.
pub fn quoted_targets(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (i, quoted) in text.split('"').enumerate() {
        if i % 2 == 0 {
            continue; // outside quotes
        }
        let lower = quoted.to_ascii_lowercase();
        for prefix in ["%dp0%\\", "%~dp0\\", "%dp0%", "%~dp0"] {
            if lower.starts_with(prefix) {
                let rest = quoted[prefix.len()..].trim_start_matches(['\\', '/']);
                if !rest.is_empty() && !rest.contains('%') {
                    out.push(rest.to_owned());
                }
                break;
            }
        }
    }
    out
}

/// Whether `path` is inside `folder` (both canonical, compared by
/// component without regard to case).
fn inside(path: &Path, folder: &Path) -> bool {
    let norm = |p: &Path| -> Vec<String> {
        p.components()
            .filter(|c| !matches!(c, Component::CurDir))
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect()
    };
    let (path, folder) = (norm(path), norm(folder));
    path.len() > folder.len() && path[..folder.len()] == folder[..]
}

/// `path` resolved (links followed), without the `\\?\` prefix.
fn canonical(path: &Path) -> Option<PathBuf> {
    let full = std::fs::canonicalize(path).ok()?;
    let text = full.to_string_lossy();
    Some(PathBuf::from(
        text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned(),
    ))
}

/// Resolves `program` (found on `PATH`) to what to start. `.exe`: itself.
/// `.cmd`/`.bat`: the program it launches (see the module documentation);
/// `find_node` finds `node.exe` on `PATH` for script launchers. Anything
/// else, or a launcher that can't be read or points outside its folder:
/// a readable reason.
pub fn resolve(program: &Path, find_node: &dyn Fn() -> Option<PathBuf>) -> Result<Launch, String> {
    let name = program
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    match extension(program).as_str() {
        "exe" => return Ok(Launch::direct(program.to_path_buf())),
        "cmd" | "bat" => {}
        _ => return Err(format!("{name} is not a program the app can start.")),
    }
    let text = std::fs::read_to_string(program)
        .map_err(|err| format!("The launcher {name} can't be read: {err}."))?;
    let folder = program
        .parent()
        .and_then(canonical)
        .ok_or_else(|| format!("The folder of {name} can't be read."))?;
    let outside = || {
        format!(
            "The launcher {name} starts something outside its own folder, so the app won't use it."
        )
    };
    let mut native = None;
    let mut script = None;
    for target in quoted_targets(&text) {
        let target_path = folder.join(&target);
        match extension(&target_path).as_str() {
            "exe" if target.eq_ignore_ascii_case("node.exe") => {} // the `IF EXIST` check
            "exe" => native = native.or(Some(target_path)),
            "cmd" | "bat" | "ps1" => return Err(outside()),
            _ => script = script.or(Some(target_path)),
        }
    }
    if let Some(exe) = native {
        let exe =
            canonical(&exe).ok_or_else(|| format!("The program {name} launches doesn't exist."))?;
        if !inside(&exe, &folder) {
            return Err(outside());
        }
        return Ok(Launch::direct(exe));
    }
    let Some(script) = script else {
        return Err(format!(
            "The launcher {name} has a form the app doesn't know, so it won't use it."
        ));
    };
    let script =
        canonical(&script).ok_or_else(|| format!("The script {name} launches doesn't exist."))?;
    if !inside(&script, &folder) {
        return Err(outside());
    }
    let local_node = folder.join("node.exe");
    let node = if local_node.is_file() {
        local_node
    } else {
        find_node()
            .filter(|node| extension(node) == "exe" && node.is_absolute())
            .ok_or_else(|| format!("{name} needs Node.js, which wasn't found."))?
    };
    Ok(Launch {
        program: node,
        prefix_args: vec![script.into_os_string()],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "core-agents-launch-{name}-{}",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(canonical(&path).unwrap())
        }

        fn file(&self, rest: &str, text: &str) -> PathBuf {
            let path = self.0.join(rest);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const NATIVE: &str = "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n\
:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n\"%dp0%\\node_modules\\@opencode\\cli\\bin\\opencode.exe\"   %*\r\n";

    const NODE: &str = "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n\
:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n\
) ELSE (\r\n  SET \"_prog=node\"\r\n  SET PATHEXT=%PATHEXT:;.JS;=;%\r\n)\r\n\r\nendLocal & goto \
#_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\"  \"%dp0%\\node_modules\\pkg\\cli.js\" %*\r\n";

    fn no_node() -> Option<PathBuf> {
        None
    }

    #[test]
    fn quoted_targets_are_read_from_the_launcher() {
        assert_eq!(
            quoted_targets(NATIVE),
            vec![r"node_modules\@opencode\cli\bin\opencode.exe"]
        );
        assert_eq!(
            quoted_targets(NODE),
            vec!["node.exe", r"node_modules\pkg\cli.js"]
        );
    }

    #[test]
    fn an_exe_is_started_directly_and_other_files_are_refused() {
        let exe = PathBuf::from(r"C:\tools\claude.exe");
        assert_eq!(resolve(&exe, &no_node), Ok(Launch::direct(exe)));
        let err = resolve(Path::new(r"C:\tools\opencode.ps1"), &no_node).unwrap_err();
        assert!(err.contains("not a program"), "{err}");
    }

    #[test]
    fn a_native_npm_launcher_resolves_to_its_exe() {
        let dir = TempDir::new("native");
        let exe = dir.file(r"node_modules\@opencode\cli\bin\opencode.exe", "MZ");
        let launcher = dir.file("opencode.cmd", NATIVE);
        assert_eq!(resolve(&launcher, &no_node), Ok(Launch::direct(exe)));
    }

    #[test]
    fn a_node_launcher_resolves_to_node_and_the_script() {
        let dir = TempDir::new("node");
        let script = dir.file(r"node_modules\pkg\cli.js", "//");
        let launcher = dir.file("tool.cmd", NODE);
        // node.exe from PATH when the folder has none.
        let node = PathBuf::from(r"C:\Program Files\nodejs\node.exe");
        let found = node.clone();
        let launch = resolve(&launcher, &move || Some(found.clone())).unwrap();
        assert_eq!(launch.program, node);
        assert_eq!(launch.prefix_args, vec![script.clone().into_os_string()]);
        assert_eq!(
            launch.args(["run".into()]),
            vec![script.clone().into_os_string(), "run".into()]
        );
        // node.exe in the launcher's folder wins.
        let local = dir.file("node.exe", "MZ");
        assert_eq!(resolve(&launcher, &no_node).unwrap().program, local);
        std::fs::remove_file(&local).unwrap();
        // No Node at all.
        let err = resolve(&launcher, &no_node).unwrap_err();
        assert!(err.contains("Node.js"), "{err}");
    }

    #[test]
    fn targets_outside_the_launchers_folder_are_refused() {
        let dir = TempDir::new("outside");
        let other = TempDir::new("elsewhere");
        let evil = other.file("evil.exe", "MZ");
        dir.file(r"sub\x.exe", "MZ");
        // `..` out of the folder.
        let rel = format!(
            "\"%dp0%\\..\\{}\\evil.exe\" %*\r\n",
            other.0.file_name().unwrap().to_string_lossy()
        );
        assert!(evil.exists());
        let launcher = dir.file("a.cmd", &rel);
        let err = resolve(&launcher, &no_node).unwrap_err();
        assert!(err.contains("outside its own folder"), "{err}");
        // A launcher of a launcher.
        let launcher = dir.file("b.cmd", "\"%dp0%\\sub\\other.cmd\" %*\r\n");
        assert!(resolve(&launcher, &no_node).is_err());
        // An absolute path is not a %dp0% target: unknown form.
        let launcher = dir.file("c.cmd", &format!("\"{}\" %*\r\n", evil.display()));
        let err = resolve(&launcher, &no_node).unwrap_err();
        assert!(err.contains("doesn't know"), "{err}");
        // A target that doesn't exist.
        let launcher = dir.file("d.cmd", "\"%dp0%\\missing.exe\" %*\r\n");
        assert!(
            resolve(&launcher, &no_node)
                .unwrap_err()
                .contains("doesn't exist")
        );
    }

    #[test]
    fn inside_compares_components() {
        assert!(inside(Path::new(r"C:\a\b\c.exe"), Path::new(r"C:\A\b")));
        assert!(!inside(Path::new(r"C:\a\bc\c.exe"), Path::new(r"C:\a\b")));
        assert!(!inside(Path::new(r"C:\a\b"), Path::new(r"C:\a\b")));
    }
}
