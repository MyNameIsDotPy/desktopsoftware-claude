// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The original start types of the services this app changed
//! (`service-backups.json` in the app's data folder), so "Revert" restores
//! exactly what Windows had.
//!
//! The Services page and the agents' `system.service_start_type` step both
//! go through [`ServiceBackups`], so there is one backup and one set of
//! rules: the very first original of a service is kept, written to disk
//! before the start type changes, and dropped again when the change fails.
//!
//! The Windows calls are passed in (`read` and `set`), so the rules are
//! tested without touching a real service.

use std::collections::BTreeMap;
use std::io::{Error, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use crate::services::StartType;

/// The file name in the app's data folder.
pub const FILE_NAME: &str = "service-backups.json";

/// Services and the start type they had before this app first changed them.
pub type Originals = BTreeMap<String, StartType>;

/// The backup file of the original start types.
#[derive(Debug, Clone)]
pub struct ServiceBackups {
    path: PathBuf,
}

/// Reading, changing and saving the backups: one at a time (in this process).
fn lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|held| held.into_inner())
}

impl ServiceBackups {
    /// The backups in `path` (the app passes `<data dir>/service-backups.json`).
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The backups in the data folder `data_dir`.
    pub fn in_data_dir(data_dir: &Path) -> Self {
        Self::new(data_dir.join(FILE_NAME))
    }

    /// The file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Every saved original. A missing file is an empty list; a file that
    /// can't be read or is damaged is an error, never an empty list (a save
    /// on top of it would throw the originals away).
    pub fn load(&self) -> Result<Originals, String> {
        Ok(read(&self.path)?.unwrap_or_default())
    }

    fn save(&self, backups: &Originals) -> Result<(), String> {
        write(&self.path, backups).map_err(|error| error.to_string())
    }

    /// Changes the start type of `name` to `start` with `set`, after saving
    /// its original (read with `read`) if this app has not changed it
    /// before. Returns whether this call added the backup. When `set`
    /// fails, a backup this call added is removed again (nothing changed).
    pub fn set_start_type(
        &self,
        name: &str,
        start: StartType,
        read: impl FnOnce(&str) -> Result<StartType, String>,
        set: impl FnOnce(&str, StartType) -> Result<(), String>,
    ) -> Result<bool, String> {
        let _guard = lock();
        let mut backups = self.load()?;
        // Back up before writing; keep the very first original only.
        let first = !backups.contains_key(name);
        if first {
            let original = read(name)?;
            backups.insert(name.to_owned(), original);
            self.save(&backups)?;
        }
        let result = set(name, start);
        if let Err(error) = result {
            if first {
                // Nothing changed, so there is nothing to take back.
                backups.remove(name);
                let _ = self.save(&backups);
            }
            return Err(error);
        }
        Ok(first)
    }

    /// Restores the saved original of `name` with `set` and forgets the
    /// backup. Returns the original.
    pub fn revert(
        &self,
        name: &str,
        set: impl FnOnce(&str, StartType) -> Result<(), String>,
    ) -> Result<StartType, String> {
        let _guard = lock();
        let mut backups = self.load()?;
        let original = *backups
            .get(name)
            .ok_or("No saved start type for this service.")?;
        set(name, original)?;
        backups.remove(name);
        self.save(&backups)?;
        Ok(original)
    }

    /// Forgets the backup of `name` if it holds `original` (an undo put the
    /// service back to it, so this app no longer changed it). A backup with
    /// another original (an earlier change) is kept.
    pub fn forget_if(&self, name: &str, original: StartType) -> Result<bool, String> {
        let _guard = lock();
        let mut backups = self.load()?;
        if backups.get(name) != Some(&original) {
            return Ok(false);
        }
        backups.remove(name);
        self.save(&backups)?;
        Ok(true)
    }
}

/// The text of a file; `None` if there is none. One that another program,
/// such as a virus scanner, holds for a moment is asked for again.
fn read_text(path: &Path) -> Result<Option<String>, Error> {
    let mut last = None;
    for wait in [0, 50, 150, 400] {
        std::thread::sleep(Duration::from_millis(wait));
        match std::fs::read(path) {
            Ok(bytes) => return Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => last = Some(error),
        }
    }
    Err(last.unwrap_or_else(|| Error::other("the file can't be read")))
}

/// `Ok(None)` only if there is no such file.
fn read(path: &Path) -> Result<Option<Originals>, String> {
    let name = || path.file_name().unwrap_or_default().to_string_lossy();
    match read_text(path) {
        Ok(None) => Ok(None),
        Ok(Some(text)) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|error| format!("{} is damaged: {error}", name())),
        Err(error) => Err(format!("{} can't be read: {error}", name())),
    }
}

/// Writes the whole file or nothing.
fn write(path: &Path, value: &Originals) -> Result<(), Error> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let text = serde_json::to_vec_pretty(value).map_err(Error::other)?;
    let temp = path.with_extension("json.tmp");
    let mut file = std::fs::File::create(&temp)?;
    file.write_all(&text)?;
    // Or a power cut could leave the new name with nothing behind it.
    file.sync_all()?;
    drop(file);
    replace(&temp, path)
}

/// A virus scanner or an index holds new files for a moment, and Windows
/// doesn't replace them then.
fn replace(from: &Path, to: &Path) -> Result<(), Error> {
    for wait in [10, 40, 150, 400] {
        match std::fs::rename(from, to) {
            Err(error) if error.kind() == ErrorKind::PermissionDenied => {
                std::thread::sleep(Duration::from_millis(wait));
            }
            result => return result,
        }
    }
    std::fs::rename(from, to)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!(
            "core-process-service-backups-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn the_first_original_is_kept_and_saved_before_the_change() {
        let folder = scratch("first");
        let backups = ServiceBackups::in_data_dir(&folder);
        assert_eq!(backups.load().unwrap(), Originals::new());
        let added = backups
            .set_start_type(
                "DiagTrack",
                StartType::Disabled,
                |_| Ok(StartType::Automatic),
                |_, _| {
                    // The backup is on disk before the change.
                    let saved = ServiceBackups::in_data_dir(&folder).load().unwrap();
                    assert_eq!(saved.get("DiagTrack"), Some(&StartType::Automatic));
                    Ok(())
                },
            )
            .unwrap();
        assert!(added);
        // A second change keeps the very first original and reads nothing.
        let added = backups
            .set_start_type(
                "DiagTrack",
                StartType::Manual,
                |_| panic!("the original is already saved"),
                |_, _| Ok(()),
            )
            .unwrap();
        assert!(!added);
        assert_eq!(
            backups.load().unwrap().get("DiagTrack"),
            Some(&StartType::Automatic)
        );
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_failed_change_leaves_no_backup() {
        let folder = scratch("failed");
        let backups = ServiceBackups::in_data_dir(&folder);
        let error = backups
            .set_start_type(
                "Spooler",
                StartType::Disabled,
                |_| Ok(StartType::Automatic),
                |_, _| Err("Access is denied.".to_owned()),
            )
            .unwrap_err();
        assert_eq!(error, "Access is denied.");
        assert!(backups.load().unwrap().is_empty());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn revert_restores_and_forgets() {
        let folder = scratch("revert");
        let backups = ServiceBackups::in_data_dir(&folder);
        backups
            .set_start_type(
                "Spooler",
                StartType::Disabled,
                |_| Ok(StartType::Manual),
                |_, _| Ok(()),
            )
            .unwrap();
        let restored = Cell::new(None);
        let original = backups
            .revert("Spooler", |_, start| {
                restored.set(Some(start));
                Ok(())
            })
            .unwrap();
        assert_eq!(original, StartType::Manual);
        assert_eq!(restored.get(), Some(StartType::Manual));
        assert!(backups.load().unwrap().is_empty());
        assert_eq!(
            backups.revert("Spooler", |_, _| Ok(())).unwrap_err(),
            "No saved start type for this service."
        );
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn forget_if_only_drops_a_matching_original() {
        let folder = scratch("forget");
        let backups = ServiceBackups::in_data_dir(&folder);
        backups
            .set_start_type(
                "Spooler",
                StartType::Disabled,
                |_| Ok(StartType::Manual),
                |_, _| Ok(()),
            )
            .unwrap();
        assert!(!backups.forget_if("Spooler", StartType::Automatic).unwrap());
        assert_eq!(backups.load().unwrap().len(), 1);
        assert!(backups.forget_if("Spooler", StartType::Manual).unwrap());
        assert!(backups.load().unwrap().is_empty());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_damaged_file_is_not_an_empty_one() {
        let folder = scratch("damaged");
        let backups = ServiceBackups::in_data_dir(&folder);
        std::fs::write(backups.path(), "{ not json").unwrap();
        let error = backups.load().unwrap_err();
        assert!(
            error.starts_with("service-backups.json is damaged"),
            "{error}"
        );
        // Nothing is changed on top of a damaged file.
        assert!(
            backups
                .set_start_type(
                    "Spooler",
                    StartType::Disabled,
                    |_| Ok(StartType::Manual),
                    |_, _| panic!("must not change anything"),
                )
                .is_err()
        );
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn the_file_format_is_the_one_the_app_wrote() {
        // A map of service name to camelCase start type, as before.
        let folder = scratch("format");
        let backups = ServiceBackups::in_data_dir(&folder);
        std::fs::write(
            backups.path(),
            r#"{ "DiagTrack": "automatic", "Fax": "delayed" }"#,
        )
        .unwrap();
        let loaded = backups.load().unwrap();
        assert_eq!(loaded.get("DiagTrack"), Some(&StartType::Automatic));
        assert_eq!(loaded.get("Fax"), Some(&StartType::Delayed));
        std::fs::remove_dir_all(folder).unwrap();
    }
}
