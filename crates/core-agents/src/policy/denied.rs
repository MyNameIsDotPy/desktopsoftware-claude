// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The always-denied list (ADR-008): places agents never get, even inside
//! an allowed folder.
//!
//! The rules are code, not settings. Folder rules match whole path
//! components, case-insensitively; file rules match a component's name.
//! Only the components *below* a root are matched when a path is checked;
//! the root's own path is checked against the same rules once, when the
//! root is added (see [`PathPolicy::add_root`](super::PathPolicy::add_root)).
//! Extra denied paths (the app's own data folder) are matched as whole
//! paths.

use std::path::{Path, PathBuf};

use super::PolicyError;

/// Folders denied for reading and writing, matched as one component.
const DENIED_DIRS: &[(&str, &str)] = &[
    (
        "appdata",
        "application data and settings may hold credentials",
    ),
    (".ssh", "it holds SSH keys"),
    (".gnupg", "it holds GnuPG keys"),
    (".aws", "it holds cloud credentials"),
    (".azure", "it holds cloud credentials"),
    (".kube", "it holds cluster credentials"),
    (".docker", "it holds registry credentials"),
    (".claude", "it holds AI tool settings and credentials"),
    (".codex", "it holds AI tool settings and credentials"),
    (".t3", "it holds AI tool settings and credentials"),
    ("user data", "it holds browser profiles"),
    ("system volume information", "it is a Windows system folder"),
    ("$recycle.bin", "it is the Recycle Bin"),
];

/// Folders denied as a sequence of components (`.config\opencode`).
const DENIED_SEQUENCES: &[(&[&str], &str)] = &[
    (
        &[".config", "opencode"],
        "it holds AI tool settings and credentials",
    ),
    (&["firefox", "profiles"], "it holds browser profiles"),
];

/// Folders agents may read but never change.
const WRITE_DENIED_DIRS: &[(&str, &str)] = &[(
    ".git",
    "it is part of a git repository's internals, which agents may read but not change",
)];

/// What a path is being checked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Use {
    Read,
    Write,
    /// Inside a folder that is moved or renamed as a whole (ADR-008,
    /// "Moving whole folders"): git internals and `.env*` files may go
    /// along with it, every other denied location may not. Nothing inside
    /// is read.
    Carry,
}

/// The always-denied rules plus extra denied paths given by the app.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeniedList {
    extra: Vec<PathBuf>,
}

impl DeniedList {
    /// The standard rules plus `extra` paths denied as whole folders (or
    /// files), e.g. the app's own data folder. Each must be an absolute
    /// path without `..`.
    pub fn new(extra: Vec<PathBuf>) -> Result<Self, PolicyError> {
        let extra = extra
            .into_iter()
            .map(|path| super::syntax_check(&path))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { extra })
    }

    /// The extra denied paths.
    pub fn extra_paths(&self) -> &[PathBuf] {
        &self.extra
    }

    /// Checks normalised `path`, whose first `skip` normal components are
    /// a root that was already checked. Returns why the path is denied.
    pub(super) fn reason(&self, path: &Path, skip: usize, usage: Use) -> Option<String> {
        if let Some(extra) = self
            .extra
            .iter()
            .find(|extra| core_cleaner::paths::is_within(path, extra))
        {
            return Some(format!(
                "it is inside {}, which belongs to the app itself",
                extra.display()
            ));
        }
        let names = super::normal_components(path);
        for (index, name) in names.iter().enumerate().skip(skip) {
            if let Some((_, why)) = DENIED_DIRS.iter().find(|(dir, _)| dir == name) {
                return Some((*why).to_string());
            }
            if usage == Use::Write
                && let Some((_, why)) = WRITE_DENIED_DIRS.iter().find(|(dir, _)| dir == name)
            {
                return Some((*why).to_string());
            }
            for (sequence, why) in DENIED_SEQUENCES {
                let len = sequence.len();
                if index + 1 >= len && names[index + 1 - len..=index] == **sequence {
                    return Some((*why).to_string());
                }
            }
            if let Some(why) = secret_file(name, usage) {
                return Some(why.to_string());
            }
        }
        None
    }
}

/// Whether a (lower-case) name is a secret file.
fn secret_file(name: &str, usage: Use) -> Option<&'static str> {
    const KEY_FILES: &[&str] = &[".kdbx", ".pem", ".pfx", ".p12"];
    if KEY_FILES.iter().any(|ext| name.ends_with(ext)) {
        return Some("it is a key or password file");
    }
    if ["id_rsa", "id_ed25519", "id_ecdsa", "id_dsa"]
        .iter()
        .any(|key| name.starts_with(key))
    {
        return Some("it is an SSH key");
    }
    if name == ".env" || name.starts_with(".env.") {
        if usage == Use::Carry || (usage == Use::Read && name == ".env.example") {
            return None;
        }
        return Some("environment files hold secrets");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn denied(path: &str, usage: Use) -> bool {
        DeniedList::default()
            .reason(Path::new(path), 1, usage)
            .is_some()
    }

    #[test]
    fn folders_and_files() {
        for path in [
            r"C:\root\AppData\x",
            r"C:\root\a\.SSH\config",
            r"C:\root\.gnupg",
            r"C:\root\.aws\credentials",
            r"C:\root\.azure",
            r"C:\root\.kube\config",
            r"C:\root\.docker\config.json",
            r"C:\root\.claude\settings.json",
            r"C:\root\.codex",
            r"C:\root\.config\OpenCode\x.json",
            r"C:\root\.t3",
            r"C:\root\System Volume Information\x",
            r"C:\root\$RECYCLE.BIN\S-1-5-21\x",
            r"C:\root\$Recycle.Bin",
            r"C:\root\Google\Chrome\User Data\Default",
            r"C:\root\Mozilla\Firefox\Profiles\abc",
            r"C:\root\vault.KDBX",
            r"C:\root\cert.pem",
            r"C:\root\cert.pfx",
            r"C:\root\cert.p12",
            r"C:\root\id_rsa",
            r"C:\root\id_ed25519.pub",
            r"C:\root\proj\.env",
            r"C:\root\proj\.env.local",
        ] {
            assert!(denied(path, Use::Read), "{path} read");
            assert!(denied(path, Use::Write), "{path} write");
        }
    }

    #[test]
    fn git_and_env_example() {
        assert!(!denied(r"C:\root\proj\.git\HEAD", Use::Read));
        assert!(denied(r"C:\root\proj\.git\HEAD", Use::Write));
        assert!(denied(r"C:\root\proj\.git", Use::Write));
        assert!(!denied(r"C:\root\proj\.env.example", Use::Read));
        assert!(denied(r"C:\root\proj\.env.example", Use::Write));
        assert!(!denied(r"C:\root\proj\environment.txt", Use::Read));
        assert!(!denied(r"C:\root\proj\.config\other", Use::Read));
        assert!(!denied(r"C:\root\Profiles", Use::Read));
    }

    #[test]
    fn carried_along_in_a_whole_folder() {
        // Git internals and environment files go along with their folder.
        for path in [
            r"C:\root\proj\.git\HEAD",
            r"C:\root\proj\.git",
            r"C:\root\proj\.env",
            r"C:\root\proj\.env.local",
            r"C:\root\proj\src\main.rs",
        ] {
            assert!(!denied(path, Use::Carry), "{path}");
        }
        // Every other denied location never moves.
        for path in [
            r"C:\root\proj\.ssh",
            r"C:\root\proj\AppData\Local",
            r"C:\root\proj\.claude",
            r"C:\root\proj\.codex",
            r"C:\root\proj\.config\opencode",
            r"C:\root\proj\.t3",
            r"C:\root\proj\.gnupg",
            r"C:\root\proj\.aws",
            r"C:\root\proj\.azure",
            r"C:\root\proj\.kube",
            r"C:\root\proj\.docker",
            r"C:\root\proj\Chrome\User Data",
            r"C:\root\proj\Firefox\Profiles",
            r"C:\root\proj\vault.kdbx",
            r"C:\root\proj\key.pem",
            r"C:\root\proj\id_ed25519",
            r"C:\root\proj\$Recycle.Bin",
        ] {
            assert!(denied(path, Use::Carry), "{path}");
        }
    }

    #[test]
    fn only_components_below_the_root_count() {
        let list = DeniedList::default();
        let path = Path::new(r"C:\Users\x\AppData\Local\Temp\root\file.txt");
        assert!(list.reason(path, 0, Use::Read).is_some());
        assert!(list.reason(path, 6, Use::Read).is_none());
        // A sequence that starts in the root and ends below it still counts.
        let path = Path::new(r"C:\a\.config\opencode\x");
        assert!(list.reason(path, 2, Use::Read).is_some());
    }

    #[test]
    fn extra_paths() {
        let list = DeniedList::new(vec![PathBuf::from(r"C:\root\AppDataOfUtility")]).unwrap();
        assert!(
            list.reason(Path::new(r"c:\ROOT\appdataofutility\x"), 2, Use::Read)
                .is_some()
        );
        assert!(DeniedList::new(vec![PathBuf::from("relative")]).is_err());
    }
}
