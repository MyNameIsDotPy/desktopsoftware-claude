// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The path policy: which folders agents may read and change (ADR-008).
//!
//! Every path argument of every tool goes through [`PathPolicy::check_read`]
//! or [`PathPolicy::check_write`], and the executor checks again before each
//! step. A path is allowed only if all of this holds:
//!
//! - it is an absolute local drive path (`C:\...`): no relative, UNC
//!   (`\\server\share`), device or verbatim (`\\.\`, `\\?\`) paths;
//! - no component is `..`, an alternate data stream (`file:stream`), a
//!   reserved device name (`NUL`, `COM1`...), ends in a dot or space, or
//!   holds wildcard or control characters;
//! - no component is an 8.3 short name (`PROGRA~1`);
//! - it is inside an allowed [`Root`] (case-insensitive, component-wise);
//! - it is not in a Windows system folder (Windows, Program Files,
//!   ProgramData...);
//! - it is not on the always-denied list ([`DeniedList`]), even inside a
//!   root;
//! - nothing from the root down to the path is a link (symlink, junction,
//!   mount point or any other reparse point), checked by reparse *tag*:
//!   cloud placeholders (OneDrive, the `IO_REPARSE_TAG_CLOUD*` family) are
//!   ordinary files and folders;
//! - for writes: the root is [`Access::ReadWrite`] and the path is not the
//!   root itself.
//!
//! Roots are checked when added or loaded: an existing folder, not the
//! root of the Windows drive, not a link and not reached through one (its
//! final path must be its own path).
//!
//! Cloud files are allowed but never downloaded: a tool that reads file
//! content calls [`content_is_local`] first and skips files whose content
//! is online only. No check here opens a file for reading.
//!
//! The checks build on `core_cleaner::paths` (`normalize`, `is_within`)
//! and `core_files::analyze::is_system_dir`.

mod denied;
mod source;
mod win;

use std::path::{Component, Path, PathBuf, Prefix};

use serde::{Deserialize, Serialize};

pub use denied::DeniedList;
use denied::Use;
pub use source::{FixedPolicy, PolicySource};
#[cfg(test)]
pub(crate) use win::{ATTR_DIRECTORY, ATTR_RECALL_ON_DATA_ACCESS, ATTR_REPARSE_POINT, FileInfo};
pub(crate) use win::{Attributes, System};

/// What agents may do inside a root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Access {
    /// Read only: list, search, read text.
    Read,
    /// Read, and change through approved plans.
    ReadWrite,
}

/// One allowed folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Root {
    /// The folder: absolute, normalised, long names.
    pub path: PathBuf,
    /// What agents may do inside it.
    pub access: Access,
}

/// The stored form of a policy: the roots only (the denied list is code).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicySettings {
    /// The allowed folders.
    pub roots: Vec<Root>,
}

/// A root that could not be used when a policy was built.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkippedRoot {
    /// Which root (`Downloads`, or the stored path).
    pub name: String,
    /// Why, as a sentence.
    pub reason: String,
}

/// Why the policy refused a path or a root.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PolicyError {
    /// The path is not inside any allowed folder.
    #[error("{} is outside the folders agents may use.", path.display())]
    OutsideRoots {
        /// The refused path.
        path: PathBuf,
    },
    /// The path is inside a folder agents may only read.
    #[error("{} is in a folder agents may only read.", path.display())]
    ReadOnly {
        /// The refused path.
        path: PathBuf,
    },
    /// The path is an allowed folder itself, which agents may not move,
    /// rename or delete.
    #[error("{} is one of the allowed folders itself, which agents may not change.", path.display())]
    RootItself {
        /// The refused path.
        path: PathBuf,
    },
    /// The path is denied: secrets, system folders, git internals for
    /// writes, the app's own data.
    #[error("Agents may not use {}: {reason}.", path.display())]
    Denied {
        /// The refused path.
        path: PathBuf,
        /// Why, as part of a sentence.
        reason: String,
    },
    /// The path is malformed or uses a form that is refused.
    #[error("{} is not an allowed path: {reason}.", path.display())]
    Invalid {
        /// The refused path.
        path: PathBuf,
        /// Why, as part of a sentence.
        reason: String,
    },
    /// A new root overlaps an existing one.
    #[error("{} overlaps the allowed folder {}; folders may not be inside each other.", path.display(), other.display())]
    RootOverlap {
        /// The new root.
        path: PathBuf,
        /// The existing root.
        other: PathBuf,
    },
    /// No root has this path.
    #[error("{} is not one of the allowed folders.", path.display())]
    UnknownRoot {
        /// The path asked for.
        path: PathBuf,
    },
}

fn invalid(path: &Path, reason: &str) -> PolicyError {
    PolicyError::Invalid {
        path: path.to_path_buf(),
        reason: reason.to_string(),
    }
}

/// The lower-case names of the normal components of `path`.
fn normal_components(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .collect()
}

fn is_reserved_name(name: &str) -> bool {
    let base = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_lowercase();
    matches!(
        base.as_str(),
        "con" | "prn" | "aux" | "nul" | "conin$" | "conout$"
    ) || ((base.starts_with("com") || base.starts_with("lpt"))
        && base.len() == 4
        && base.as_bytes()[3].is_ascii_digit())
}

/// The structural checks that need no file system: absolute local drive
/// path, no `..`, no streams, reserved names, trailing dots or spaces,
/// wildcards or control characters. Returns the normalised path.
fn syntax_check(path: &Path) -> Result<PathBuf, PolicyError> {
    let mut components = path.components();
    match components.next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(_) => {}
            Prefix::UNC(..) | Prefix::VerbatimUNC(..) => {
                return Err(invalid(path, "network (UNC) paths are not allowed"));
            }
            Prefix::Verbatim(_) | Prefix::VerbatimDisk(_) | Prefix::DeviceNS(_) => {
                return Err(invalid(path, "device and \\\\?\\ paths are not allowed"));
            }
        },
        _ => {
            return Err(invalid(
                path,
                "it must be a full path starting with a drive",
            ));
        }
    }
    if components.next() != Some(Component::RootDir) {
        return Err(invalid(
            path,
            "it must be a full path starting with a drive",
        ));
    }
    for component in components {
        let Component::Normal(name) = component else {
            continue;
        };
        let Some(name) = name.to_str() else {
            return Err(invalid(path, "it is not valid Unicode"));
        };
        if name.contains(':') {
            return Err(invalid(path, "alternate data streams are not allowed"));
        }
        if name.ends_with('.') || name.ends_with(' ') {
            return Err(invalid(path, "a name may not end in a dot or a space"));
        }
        if name
            .chars()
            .any(|c| c.is_control() || matches!(c, '*' | '?' | '<' | '>' | '|' | '"'))
        {
            return Err(invalid(path, "it contains wildcard or control characters"));
        }
        if is_reserved_name(name) {
            return Err(invalid(path, "it uses a reserved device name"));
        }
    }
    core_cleaner::paths::normalize(path).map_err(|_| invalid(path, "\"..\" is not allowed"))
}

/// Refuses 8.3 short names: the existing part of `path` must already be
/// in its long form, and a part that does not exist yet may not contain
/// `~` (it could not be checked).
fn check_short_names(path: &Path, fs: &dyn Attributes) -> Result<(), PolicyError> {
    let existing = path
        .ancestors()
        .find(|ancestor| fs.info(ancestor).is_ok_and(|info| info.is_some()));
    let existing_len = match existing {
        Some(ancestor) => {
            let given = normal_components(ancestor);
            match win::long_path(ancestor) {
                Some(long) if normal_components(&long) == given => {}
                Some(_) => return Err(invalid(path, "short (8.3) names are not allowed")),
                None if given.iter().any(|name| name.contains('~')) => {
                    return Err(invalid(path, "short (8.3) names are not allowed"));
                }
                None => {}
            }
            given.len()
        }
        None => 0,
    };
    if normal_components(path)
        .iter()
        .skip(existing_len)
        .any(|name| name.contains('~'))
    {
        return Err(invalid(path, "short (8.3) names are not allowed"));
    }
    Ok(())
}

/// Refuses paths in or below a Windows system folder.
fn check_system(path: &Path) -> Result<(), PolicyError> {
    if path.ancestors().any(core_files::analyze::is_system_dir) {
        return Err(PolicyError::Denied {
            path: path.to_path_buf(),
            reason: "it is a Windows system folder".to_string(),
        });
    }
    Ok(())
}

/// Refuses a path if the root or any existing folder or file below it, down
/// to `path`, is a link (symlink, junction, mount point, any reparse point
/// other than a cloud placeholder). Parts that do not exist yet end the
/// walk. A part whose attributes cannot be read is refused.
fn check_links(root: &Path, path: &Path, fs: &dyn Attributes) -> Result<(), PolicyError> {
    let refuse = || invalid(path, "it goes through a link or junction");
    let mut current = root.to_path_buf();
    let below: Vec<Component> = path
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .skip(normal_components(root).len())
        .collect();
    let mut parts = below.into_iter();
    loop {
        match fs.info(&current) {
            Ok(None) => return Ok(()),
            Ok(Some(info)) if info.is_link() => return Err(refuse()),
            Ok(Some(_)) => {}
            Err(_) => return Err(invalid(path, "its attributes could not be read")),
        }
        match parts.next() {
            Some(part) => current.push(part),
            None => return Ok(()),
        }
    }
}

/// The lower-case drive prefix of a path (`c:`).
fn drive_of(path: &Path) -> Option<String> {
    match path.components().next() {
        Some(Component::Prefix(prefix)) => {
            Some(prefix.as_os_str().to_string_lossy().to_lowercase())
        }
        _ => None,
    }
}

/// Whether `path` is the root of the system drive. When the system drive
/// is unknown, every drive root counts (fail closed).
fn is_system_drive_root(path: &Path, system_drive: Option<&str>) -> bool {
    if !normal_components(path).is_empty() {
        return false;
    }
    match system_drive {
        Some(drive) => drive_of(path).as_deref() == Some(drive),
        None => true,
    }
}

/// Refuses a root reached through a link: its final path (every link on
/// the way followed) must be the root's own path.
fn check_final_path(path: &Path) -> Result<(), PolicyError> {
    let Some(resolved) = win::final_path(path) else {
        return Err(invalid(path, "its real location could not be found"));
    };
    let text = resolved.to_string_lossy();
    if text.starts_with(r"\\?\UNC\") {
        return Err(invalid(path, "it is on a network share"));
    }
    let resolved = PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text));
    if drive_of(&resolved) != drive_of(path)
        || normal_components(&resolved) != normal_components(path)
    {
        return Err(invalid(
            path,
            &format!(
                "a folder above it is a link or junction (it really is {})",
                resolved.display()
            ),
        ));
    }
    Ok(())
}

/// Checks a root and returns it normalised, in its long form.
fn validate_root(
    root: &Root,
    denied: &DeniedList,
    check_denied: bool,
    fs: &dyn Attributes,
) -> Result<Root, PolicyError> {
    let path = syntax_check(&root.path)?;
    if is_system_drive_root(&path, win::system_drive().as_deref()) {
        return Err(PolicyError::Denied {
            path,
            reason: "it is the root of the Windows drive".to_string(),
        });
    }
    check_system(&path)?;
    let usage = match root.access {
        Access::Read => Use::Read,
        Access::ReadWrite => Use::Write,
    };
    if check_denied && let Some(reason) = denied.reason(&path, 0, usage) {
        return Err(PolicyError::Denied { path, reason });
    }
    match fs.info(&path) {
        Ok(Some(info)) if info.is_link() => {
            return Err(invalid(&path, "it is a link or junction"));
        }
        Ok(Some(info)) if info.is_dir() => {}
        Ok(Some(_)) => return Err(invalid(&path, "it is not a folder")),
        Ok(None) => return Err(invalid(&path, "the folder does not exist")),
        Err(_) => return Err(invalid(&path, "its attributes could not be read")),
    }
    let long = win::long_path(&path).ok_or_else(|| invalid(&path, "it could not be resolved"))?;
    let path = syntax_check(&long)?;
    check_final_path(&path)?;
    Ok(Root {
        path,
        access: root.access,
    })
}

/// Whether the content of `path` is on this PC, so it can be read without
/// a download. False for cloud placeholders that are not downloaded
/// (OneDrive "online-only" files: `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`,
/// `RECALL_ON_OPEN`) and for offline files.
///
/// **Tools that read file content must call this and skip the file with a
/// reason when it returns false** (product decision: allow cloud files,
/// never download). The check reads attributes only, from the directory
/// entry; it never opens the file, so it never starts a download. Call it
/// on a path that already passed [`PathPolicy::check_read`].
pub fn content_is_local(path: &Path) -> Result<bool, PolicyError> {
    content_is_local_with(path, &System)
}

pub(crate) fn content_is_local_with(path: &Path, fs: &dyn Attributes) -> Result<bool, PolicyError> {
    match fs.info(path) {
        Ok(Some(info)) => Ok(info.content_is_local()),
        Ok(None) => Err(invalid(path, "it does not exist")),
        Err(_) => Err(invalid(path, "its attributes could not be read")),
    }
}

/// Roots whose final-path check already passed during one tool call or one
/// plan execution (see [`PathPolicy::check_write_cached`]). Checking where
/// a root really is opens a handle each time; a plan of 5000 moves would
/// do it tens of thousands of times. The cache is never kept across calls.
#[derive(Debug, Default)]
pub struct RootChecks {
    verified: std::sync::Mutex<std::collections::HashSet<String>>,
}

impl RootChecks {
    /// An empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    fn key(root: &Path) -> String {
        root.to_string_lossy().to_lowercase()
    }

    fn set(&self) -> std::sync::MutexGuard<'_, std::collections::HashSet<String>> {
        self.verified.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Whether `root`'s final path was checked.
    pub fn contains(&self, root: &Path) -> bool {
        self.set().contains(&Self::key(root))
    }

    fn insert(&self, root: &Path) {
        self.set().insert(Self::key(root));
    }

    /// How many roots were checked.
    pub fn len(&self) -> usize {
        self.set().len()
    }

    /// Whether no root was checked yet.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// The allowed folders and the checks every path argument goes through.
///
/// The default policy has no roots, so it refuses every path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathPolicy {
    roots: Vec<Root>,
    denied: DeniedList,
    /// Off only in tests, whose temp folders live under `AppData`.
    check_root_denied: bool,
}

impl Default for PathPolicy {
    fn default() -> Self {
        Self {
            roots: Vec::new(),
            denied: DeniedList::default(),
            check_root_denied: true,
        }
    }
}

impl PathPolicy {
    /// A policy with these roots and `extra_denied` paths (e.g. the app's
    /// own data folder). Fails on the first root that is not valid
    /// (see [`add_root`](Self::add_root)).
    pub fn new(roots: Vec<Root>, extra_denied: Vec<PathBuf>) -> Result<Self, PolicyError> {
        let mut policy = Self {
            denied: DeniedList::new(extra_denied)?,
            ..Self::default()
        };
        for root in roots {
            policy.add_root(root)?;
        }
        Ok(policy)
    }

    /// The default policy: Downloads, Desktop and Documents as ReadWrite,
    /// found with the Known Folder API (so OneDrive redirection is
    /// followed). A folder that cannot be found or used is skipped and
    /// listed in the second value.
    pub fn with_defaults(
        extra_denied: Vec<PathBuf>,
    ) -> Result<(Self, Vec<SkippedRoot>), PolicyError> {
        let mut policy = Self::new(Vec::new(), extra_denied)?;
        let mut skipped = Vec::new();
        for folder in win::KnownFolder::ALL {
            let added = win::known_folder(folder).and_then(|path| {
                policy
                    .add_root(Root {
                        path,
                        access: Access::ReadWrite,
                    })
                    .map_err(|err| err.to_string())
            });
            if let Err(reason) = added {
                skipped.push(SkippedRoot {
                    name: folder.name().to_string(),
                    reason,
                });
            }
        }
        Ok((policy, skipped))
    }

    /// A policy from stored settings. Roots that are no longer valid are
    /// skipped and listed in the second value.
    pub fn from_settings(
        settings: PolicySettings,
        extra_denied: Vec<PathBuf>,
    ) -> Result<(Self, Vec<SkippedRoot>), PolicyError> {
        let mut policy = Self::new(Vec::new(), extra_denied)?;
        let skipped = policy.add_roots_skipping(settings.roots);
        Ok((policy, skipped))
    }

    /// Adds each root that passes [`add_root`](Self::add_root) and reports
    /// the others.
    fn add_roots_skipping(&mut self, roots: Vec<Root>) -> Vec<SkippedRoot> {
        let mut skipped = Vec::new();
        for root in roots {
            let name = root.path.display().to_string();
            if let Err(err) = self.add_root(root) {
                skipped.push(SkippedRoot {
                    name,
                    reason: err.to_string(),
                });
            }
        }
        skipped
    }

    /// The stored form: the roots.
    pub fn settings(&self) -> PolicySettings {
        PolicySettings {
            roots: self.roots.clone(),
        }
    }

    /// A policy for unit tests: temp folders live under `AppData`, which
    /// is denied as a root, so the denied list is not applied to the roots'
    /// own paths. Every check *below* the roots is the real one.
    #[cfg(test)]
    pub(crate) fn for_tests(roots: Vec<Root>) -> Result<Self, PolicyError> {
        let mut policy = Self {
            check_root_denied: false,
            ..Self::default()
        };
        for root in roots {
            policy.add_root(root)?;
        }
        Ok(policy)
    }

    /// The roots.
    pub fn roots(&self) -> &[Root] {
        &self.roots
    }

    /// The denied list.
    pub fn denied(&self) -> &DeniedList {
        &self.denied
    }

    /// Adds a root. It must be an existing folder given as an absolute
    /// local drive path, not the root of the Windows drive, not a link and
    /// not reached through one (its final path must be its own), not a
    /// system folder, not on the denied list, and not inside or around
    /// another root. Cloud placeholder folders (OneDrive) count as folders.
    pub fn add_root(&mut self, root: Root) -> Result<(), PolicyError> {
        self.add_root_with(root, &System)
    }

    fn add_root_with(&mut self, root: Root, fs: &dyn Attributes) -> Result<(), PolicyError> {
        let root = validate_root(&root, &self.denied, self.check_root_denied, fs)?;
        if let Some(other) = self.roots.iter().find(|other| {
            core_cleaner::paths::is_within(&root.path, &other.path)
                || core_cleaner::paths::is_within(&other.path, &root.path)
        }) {
            return Err(PolicyError::RootOverlap {
                path: root.path,
                other: other.path.clone(),
            });
        }
        self.roots.push(root);
        Ok(())
    }

    fn root_index(&self, path: &Path) -> Result<usize, PolicyError> {
        let unknown = || PolicyError::UnknownRoot {
            path: path.to_path_buf(),
        };
        let path = syntax_check(path).map_err(|_| unknown())?;
        self.roots
            .iter()
            .position(|root| {
                core_cleaner::paths::is_within(&path, &root.path)
                    && core_cleaner::paths::is_within(&root.path, &path)
            })
            .ok_or_else(unknown)
    }

    /// Removes the root at `path` and returns it.
    pub fn remove_root(&mut self, path: &Path) -> Result<Root, PolicyError> {
        let index = self.root_index(path)?;
        Ok(self.roots.remove(index))
    }

    /// Changes what agents may do in the root at `path`; the root is
    /// checked again for the new access.
    pub fn set_access(&mut self, path: &Path, access: Access) -> Result<(), PolicyError> {
        let index = self.root_index(path)?;
        let root = Root {
            path: self.roots[index].path.clone(),
            access,
        };
        self.roots[index] = validate_root(&root, &self.denied, self.check_root_denied, &System)?;
        Ok(())
    }

    fn check(&self, path: &Path, usage: Use, fs: &dyn Attributes) -> Result<PathBuf, PolicyError> {
        self.check_with(path, usage, fs, None)
    }

    fn check_with(
        &self,
        path: &Path,
        usage: Use,
        fs: &dyn Attributes,
        checks: Option<&RootChecks>,
    ) -> Result<PathBuf, PolicyError> {
        let normalized = syntax_check(path)?;
        check_short_names(&normalized, fs)?;
        let root = self
            .roots
            .iter()
            .find(|root| core_cleaner::paths::is_within(&normalized, &root.path))
            .ok_or_else(|| PolicyError::OutsideRoots {
                path: normalized.clone(),
            })?;
        check_system(&normalized)?;
        let skip = normal_components(&root.path).len();
        // The path with the root's own spelling, so later comparisons with
        // the root are exact.
        let below: Vec<Component> = normalized
            .components()
            .filter(|c| matches!(c, Component::Normal(_)))
            .skip(skip)
            .collect();
        let mut resolved = root.path.clone();
        resolved.extend(below.iter());
        if let Some(reason) = self.denied.reason(&resolved, skip, usage) {
            return Err(PolicyError::Denied {
                path: resolved,
                reason,
            });
        }
        check_links(&root.path, &resolved, fs)?;
        if usage == Use::Write {
            if root.access != Access::ReadWrite {
                return Err(PolicyError::ReadOnly { path: resolved });
            }
            if below.is_empty() {
                return Err(PolicyError::RootItself { path: resolved });
            }
            // A link may have appeared above the root since it was added
            // (ADR-008): writes re-check where the root really is, once per
            // root within one tool call or plan execution when `checks` is
            // given.
            match checks {
                Some(checks) if checks.contains(&root.path) => {}
                Some(checks) => {
                    check_final_path(&root.path)?;
                    checks.insert(&root.path);
                }
                None => check_final_path(&root.path)?,
            }
        }
        Ok(resolved)
    }

    /// Like [`check_write`](Self::check_write), but the root's final-path
    /// check is made once per root and remembered in `checks`, which must
    /// live no longer than one tool call or one plan execution
    /// ([`ToolCtx`](crate::ToolCtx) holds one).
    pub fn check_write_cached(
        &self,
        path: &Path,
        checks: &RootChecks,
    ) -> Result<PathBuf, PolicyError> {
        self.check_with(path, Use::Write, &System, Some(checks))
    }

    /// Why `path` may not go along when the folder holding it is moved or
    /// renamed as a whole (ADR-008, "Moving whole folders"), or `None`.
    ///
    /// `path` is an entry found by listing a folder that already passed
    /// [`check_write`](Self::check_write), so it is normalised and inside a
    /// root. Git internals, `.env*` files and links may go along; every
    /// other always-denied location (secrets, AI tool and browser data,
    /// `AppData`, password and key files, the app's own data) may not.
    /// Only the names are looked at; nothing is opened or read.
    pub fn carry_denied(&self, path: &Path) -> Option<String> {
        let Some(root) = self
            .roots
            .iter()
            .find(|root| core_cleaner::paths::is_within(path, &root.path))
        else {
            return Some("it is outside the folders agents may use".to_string());
        };
        let skip = normal_components(&root.path).len();
        self.denied.reason(path, skip, Use::Carry)
    }

    /// Checks that agents may read `path` and returns the normalised path
    /// the tool must use instead of the argument.
    pub fn check_read(&self, path: &Path) -> Result<PathBuf, PolicyError> {
        self.check(path, Use::Read, &System)
    }

    /// Checks that agents may change `path`: everything
    /// [`check_read`](Self::check_read) checks, plus the root is
    /// [`Access::ReadWrite`], the path is not the root itself and not in a
    /// git repository's internals, and the root is still where it was (no
    /// link has appeared above it since it was added). The path need not
    /// exist yet. Returns the normalised path the tool must use.
    pub fn check_write(&self, path: &Path) -> Result<PathBuf, PolicyError> {
        self.check(path, Use::Write, &System)
    }
}

#[cfg(all(test, windows))]
mod tests;
