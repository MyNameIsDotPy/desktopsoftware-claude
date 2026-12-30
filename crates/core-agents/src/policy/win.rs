// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Windows calls the policy needs: Known Folder paths (so OneDrive
//! redirection is followed) and long/short (8.3) name expansion.
//! Other platforms get stand-ins so the crate still builds there.

use std::path::{Path, PathBuf};

/// The default roots, by Known Folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KnownFolder {
    Downloads,
    Desktop,
    Documents,
}

impl KnownFolder {
    pub(super) const ALL: [Self; 3] = [Self::Downloads, Self::Desktop, Self::Documents];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Downloads => "Downloads",
            Self::Desktop => "Desktop",
            Self::Documents => "Documents",
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows::Win32::Storage::FileSystem::GetLongPathNameW;
    #[cfg(test)]
    use windows::Win32::Storage::FileSystem::GetShortPathNameW;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{
        FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, KF_FLAG_DEFAULT,
        SHGetKnownFolderPath,
    };
    use windows::core::PCWSTR;

    pub(in super::super) fn known_folder(folder: KnownFolder) -> Result<PathBuf, String> {
        let id = match folder {
            KnownFolder::Downloads => FOLDERID_Downloads,
            KnownFolder::Desktop => FOLDERID_Desktop,
            KnownFolder::Documents => FOLDERID_Documents,
        };
        // SAFETY: `id` is a valid GUID; the returned buffer is freed with
        // CoTaskMemFree as the API requires, also when it is empty.
        unsafe {
            let raw = SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None)
                .map_err(|err| format!("Windows could not find the folder ({err})."))?;
            let path = raw.to_string();
            CoTaskMemFree(Some(raw.0 as *const _));
            path.map(PathBuf::from)
                .map_err(|_| "The folder's path is not valid Unicode.".to_string())
        }
    }

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    /// Calls a "fill this buffer" path API until the buffer is big enough.
    fn call(path: &Path, api: unsafe fn(PCWSTR, Option<&mut [u16]>) -> u32) -> Option<PathBuf> {
        let input = wide(path);
        let mut buffer = vec![0u16; 260];
        for _ in 0..4 {
            // SAFETY: `input` is NUL-terminated and outlives the call; the
            // API writes at most `buffer.len()` units.
            let len = unsafe { api(PCWSTR(input.as_ptr()), Some(&mut buffer)) } as usize;
            if len == 0 {
                return None;
            }
            if len < buffer.len() {
                return Some(PathBuf::from(OsString::from_wide(&buffer[..len])));
            }
            buffer.resize(len + 1, 0);
        }
        None
    }

    unsafe fn long_api(input: PCWSTR, out: Option<&mut [u16]>) -> u32 {
        // SAFETY: forwarded from `call`.
        unsafe { GetLongPathNameW(input, out) }
    }

    #[cfg(test)]
    unsafe fn short_api(input: PCWSTR, out: Option<&mut [u16]>) -> u32 {
        // SAFETY: forwarded from `call`.
        unsafe { GetShortPathNameW(input, out) }
    }

    /// The long form of an existing path (`None` if it cannot be expanded).
    pub(in super::super) fn long_path(path: &Path) -> Option<PathBuf> {
        call(path, long_api)
    }

    /// The short (8.3) form of an existing path.
    #[cfg(test)]
    pub(in super::super) fn short_path(path: &Path) -> Option<PathBuf> {
        call(path, short_api)
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub(in super::super) fn known_folder(_folder: KnownFolder) -> Result<PathBuf, String> {
        Err("Known folders are only available on Windows.".to_string())
    }

    pub(in super::super) fn long_path(path: &Path) -> Option<PathBuf> {
        Some(path.to_path_buf())
    }
}

pub(super) use imp::*;
