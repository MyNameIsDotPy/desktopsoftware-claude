// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Where OneDrive is (ADR-008, "OneDrive boundary"): "inside OneDrive"
//! means under a folder OneDrive registered for one of its accounts, the
//! `UserFolder` value of each `HKCU\Software\Microsoft\OneDrive\Accounts\*`
//! key (`Personal`, `Business1`...). An item there may not be moved out of
//! it: Windows would download it first, and agents never download.
//!
//! The registry is read behind [`OneDriveFolders`] so tests can fake it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Where the registered OneDrive folders come from.
pub(crate) trait OneDriveFolders: Send + Sync {
    /// The `UserFolder` of every OneDrive account (any order; empty when
    /// OneDrive is not set up or cannot be read).
    fn user_folders(&self) -> Vec<PathBuf>;
}

/// A shared [`OneDriveFolders`].
pub(crate) type OneDrive = Arc<dyn OneDriveFolders>;

/// The registry of the current user.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Registry;

/// The OneDrive accounts key under `HKEY_CURRENT_USER`.
#[cfg(windows)]
const ACCOUNTS_KEY: &str = r"Software\Microsoft\OneDrive\Accounts";

impl OneDriveFolders for Registry {
    #[cfg(windows)]
    fn user_folders(&self) -> Vec<PathBuf> {
        use winreg::RegKey;
        use winreg::enums::{HKEY_CURRENT_USER, KEY_READ};

        let Ok(accounts) =
            RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(ACCOUNTS_KEY, KEY_READ)
        else {
            return Vec::new();
        };
        let raw: Vec<String> = accounts
            .enum_keys()
            .filter_map(Result::ok)
            .filter_map(|name| accounts.open_subkey_with_flags(&name, KEY_READ).ok())
            .filter_map(|account| account.get_value::<String, _>("UserFolder").ok())
            .collect();
        clean(raw)
    }

    #[cfg(not(windows))]
    fn user_folders(&self) -> Vec<PathBuf> {
        Vec::new()
    }
}

/// Usable folders from raw registry values: absolute drive paths,
/// normalised; empty, relative or malformed values are left out.
pub(crate) fn clean(raw: Vec<String>) -> Vec<PathBuf> {
    raw.into_iter()
        .map(|value| value.trim().trim_end_matches(['\\', '/']).to_owned())
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| {
            matches!(
                path.components().next(),
                Some(std::path::Component::Prefix(prefix))
                    if matches!(prefix.kind(), std::path::Prefix::Disk(_))
            ) && path.has_root()
        })
        .filter_map(|path| core_cleaner::paths::normalize(&path).ok())
        .collect()
}

/// The registered OneDrive folder `path` is in, if any.
pub(crate) fn home_of<'a>(folders: &'a [PathBuf], path: &Path) -> Option<&'a PathBuf> {
    folders
        .iter()
        .find(|folder| core_cleaner::paths::is_within(path, folder))
}

/// A fixed list of folders, for tests.
#[cfg(test)]
pub(crate) struct Fixed(pub Vec<PathBuf>);

#[cfg(test)]
impl OneDriveFolders for Fixed {
    fn user_folders(&self) -> Vec<PathBuf> {
        self.0.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_keeps_absolute_drive_paths() {
        let folders = clean(vec![
            r"C:\Users\me\OneDrive".into(),
            r"  D:\Work\OneDrive - Contoso\  ".into(),
            String::new(),
            "relative".into(),
            r"\\server\share\OneDrive".into(),
            r"C:\a\..\b".into(),
        ]);
        assert_eq!(
            folders,
            [
                PathBuf::from(r"C:\Users\me\OneDrive"),
                PathBuf::from(r"D:\Work\OneDrive - Contoso"),
            ]
        );
    }

    #[test]
    fn home_is_the_registered_folder_around_a_path() {
        let folders = vec![
            PathBuf::from(r"C:\Users\me\OneDrive"),
            PathBuf::from(r"C:\Users\me\OneDrive - Contoso"),
        ];
        assert_eq!(
            home_of(&folders, Path::new(r"c:\users\ME\onedrive\Documents\a.txt")),
            Some(&folders[0])
        );
        assert_eq!(
            home_of(&folders, Path::new(r"C:\Users\me\OneDrive - Contoso\x")),
            Some(&folders[1])
        );
        assert_eq!(
            home_of(&folders, Path::new(r"C:\Users\me\OneDriveX\a")),
            None
        );
        assert_eq!(home_of(&folders, Path::new(r"C:\Users\me\Downloads")), None);
    }

    /// Reads the real registry without changing it; whatever is there must
    /// come back as absolute paths.
    #[test]
    fn the_registry_reader_returns_clean_paths() {
        for folder in Registry.user_folders() {
            assert!(folder.is_absolute(), "{}", folder.display());
        }
    }
}
