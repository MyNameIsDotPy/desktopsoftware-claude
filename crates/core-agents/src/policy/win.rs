// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Windows calls the policy needs: Known Folder paths (so OneDrive
//! redirection is followed), long/short (8.3) name expansion, file
//! attributes with the reparse tag, and the final path of a folder.
//!
//! None of these reads file content, so none of them makes OneDrive (or
//! another cloud provider) download a placeholder: attributes come from
//! `FindFirstFileW` (a directory listing entry), and the final path from a
//! handle opened for attributes only. Other platforms get stand-ins so the
//! crate still builds there.

use std::path::{Path, PathBuf};

/// `FILE_ATTRIBUTE_DIRECTORY`.
pub(crate) const ATTR_DIRECTORY: u32 = 0x10;
/// `FILE_ATTRIBUTE_REPARSE_POINT`.
pub(crate) const ATTR_REPARSE_POINT: u32 = 0x400;
/// `FILE_ATTRIBUTE_OFFLINE`.
pub(crate) const ATTR_OFFLINE: u32 = 0x1000;
/// `FILE_ATTRIBUTE_RECALL_ON_OPEN`.
pub(crate) const ATTR_RECALL_ON_OPEN: u32 = 0x4_0000;
/// `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`.
pub(crate) const ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;

/// `IO_REPARSE_TAG_CLOUD`; the family `IO_REPARSE_TAG_CLOUD_1` to `_F`
/// differs only in bits 12-15 (`IO_REPARSE_TAG_CLOUD_MASK` = 0xF000).
const REPARSE_TAG_CLOUD: u32 = 0x9000_001A;
const REPARSE_TAG_CLOUD_MASK: u32 = 0x0000_F000;

/// Whether a reparse tag is a cloud file placeholder (OneDrive and other
/// Cloud Files API providers). Those are files and folders, not links.
pub(crate) fn is_cloud_tag(tag: u32) -> bool {
    tag & !REPARSE_TAG_CLOUD_MASK == REPARSE_TAG_CLOUD
}

/// The attributes of one path, as a directory listing reports them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileInfo {
    /// `FILE_ATTRIBUTE_*` bits.
    pub attributes: u32,
    /// The reparse tag when [`ATTR_REPARSE_POINT`] is set, else 0.
    pub reparse_tag: u32,
}

impl FileInfo {
    /// A folder.
    pub(crate) fn is_dir(self) -> bool {
        self.attributes & ATTR_DIRECTORY != 0
    }

    /// A link: a reparse point other than a cloud placeholder (symlink,
    /// junction, mount point, or any other tag).
    pub(crate) fn is_link(self) -> bool {
        self.attributes & ATTR_REPARSE_POINT != 0 && !is_cloud_tag(self.reparse_tag)
    }

    /// A cloud placeholder (OneDrive), downloaded or not.
    pub(crate) fn is_cloud(self) -> bool {
        self.attributes & ATTR_REPARSE_POINT != 0 && is_cloud_tag(self.reparse_tag)
    }

    /// Whether reading the content would need a download first.
    pub(crate) fn content_is_local(self) -> bool {
        self.attributes & (ATTR_RECALL_ON_DATA_ACCESS | ATTR_RECALL_ON_OPEN | ATTR_OFFLINE) == 0
    }
}

/// Where the policy reads attributes from; tests substitute values that
/// cannot be made for real (cloud placeholders).
pub(crate) trait Attributes {
    /// The attributes of `path`, `None` if it does not exist.
    fn info(&self, path: &Path) -> std::io::Result<Option<FileInfo>>;
}

/// The real file system.
pub(crate) struct System;

impl Attributes for System {
    fn info(&self, path: &Path) -> std::io::Result<Option<FileInfo>> {
        imp::find_info(path)
    }
}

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

/// The drive of `%SystemRoot%` in lower case (`c:`), if known.
pub(super) fn system_drive() -> Option<String> {
    let root = std::env::var("SystemRoot")
        .or_else(|_| std::env::var("windir"))
        .ok()?;
    let drive: String = root.chars().take(2).collect();
    (drive.len() == 2 && drive.ends_with(':')).then(|| drive.to_lowercase())
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows::Win32::Foundation::CloseHandle;
    #[cfg(test)]
    use windows::Win32::Storage::FileSystem::GetShortPathNameW;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FindClose, FindFirstFileW,
        GETFINALPATHNAMEBYHANDLE_FLAGS, GetFileAttributesW, GetFinalPathNameByHandleW,
        GetLongPathNameW, INVALID_FILE_ATTRIBUTES, OPEN_EXISTING, VOLUME_NAME_DOS,
        WIN32_FIND_DATAW,
    };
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

    fn io_error(err: &windows::core::Error) -> std::io::Error {
        // HRESULT_FROM_WIN32 keeps the Win32 code in the low 16 bits.
        std::io::Error::from_raw_os_error(err.code().0 & 0xFFFF)
    }

    /// Attributes and reparse tag from the directory entry of `path`.
    /// The file is not opened.
    pub(in super::super) fn find_info(path: &Path) -> std::io::Result<Option<FileInfo>> {
        const ERROR_FILE_NOT_FOUND: i32 = 2;
        const ERROR_PATH_NOT_FOUND: i32 = 3;
        let input = wide(path);
        if path.parent().is_none() {
            // A drive root has no directory entry; it is never a link.
            // SAFETY: `input` is NUL-terminated.
            let attributes = unsafe { GetFileAttributesW(PCWSTR(input.as_ptr())) };
            if attributes == INVALID_FILE_ATTRIBUTES {
                let err = std::io::Error::last_os_error();
                return match err.raw_os_error() {
                    Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) => Ok(None),
                    _ => Err(err),
                };
            }
            return Ok(Some(FileInfo {
                attributes,
                reparse_tag: 0,
            }));
        }
        let mut data = WIN32_FIND_DATAW::default();
        // SAFETY: `input` is NUL-terminated and `data` is a valid out
        // pointer; the search handle is closed right away. The path has no
        // wildcards (the policy refuses them before).
        let handle = match unsafe { FindFirstFileW(PCWSTR(input.as_ptr()), &mut data) } {
            Ok(handle) => handle,
            Err(err) => {
                let err = io_error(&err);
                return match err.raw_os_error() {
                    Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) => Ok(None),
                    _ => Err(err),
                };
            }
        };
        // SAFETY: `handle` came from FindFirstFileW.
        let _ = unsafe { FindClose(handle) };
        let reparse_tag = if data.dwFileAttributes & ATTR_REPARSE_POINT != 0 {
            data.dwReserved0
        } else {
            0
        };
        Ok(Some(FileInfo {
            attributes: data.dwFileAttributes,
            reparse_tag,
        }))
    }

    /// The final path of an existing folder, following every link on the
    /// way (`\\?\` form). The handle is opened for attributes only.
    pub(in super::super) fn final_path(path: &Path) -> Option<PathBuf> {
        let input = wide(path);
        // SAFETY: `input` is NUL-terminated; no data access is requested,
        // so no cloud download is started; the handle is closed below.
        let handle = unsafe {
            CreateFileW(
                PCWSTR(input.as_ptr()),
                FILE_READ_ATTRIBUTES.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                None,
            )
        }
        .ok()?;
        let mut buffer = vec![0u16; 512];
        let mut result = None;
        for _ in 0..4 {
            // SAFETY: `handle` is open; the API writes at most
            // `buffer.len()` units.
            let len = unsafe {
                GetFinalPathNameByHandleW(
                    handle,
                    &mut buffer,
                    // FILE_NAME_NORMALIZED | VOLUME_NAME_DOS: both are 0.
                    GETFINALPATHNAMEBYHANDLE_FLAGS(FILE_NAME_NORMALIZED.0 | VOLUME_NAME_DOS.0),
                )
            } as usize;
            if len == 0 {
                break;
            }
            if len < buffer.len() {
                result = Some(PathBuf::from(OsString::from_wide(&buffer[..len])));
                break;
            }
            buffer.resize(len + 1, 0);
        }
        // SAFETY: `handle` came from CreateFileW.
        let _ = unsafe { CloseHandle(handle) };
        result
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

    pub(in super::super) fn find_info(path: &Path) -> std::io::Result<Option<FileInfo>> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => Ok(Some(FileInfo {
                attributes: if meta.is_dir() { ATTR_DIRECTORY } else { 0 }
                    | if meta.file_type().is_symlink() {
                        ATTR_REPARSE_POINT
                    } else {
                        0
                    },
                reparse_tag: 0,
            })),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    pub(in super::super) fn final_path(path: &Path) -> Option<PathBuf> {
        std::fs::canonicalize(path).ok()
    }

    pub(in super::super) fn long_path(path: &Path) -> Option<PathBuf> {
        Some(path.to_path_buf())
    }
}

pub(super) use imp::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_tags() {
        assert!(is_cloud_tag(0x9000_001A)); // IO_REPARSE_TAG_CLOUD
        assert!(is_cloud_tag(0x9000_101A)); // _CLOUD_1
        assert!(is_cloud_tag(0x9000_601A)); // _CLOUD_6 (OneDrive)
        assert!(is_cloud_tag(0x9000_F01A)); // _CLOUD_F
        assert!(!is_cloud_tag(0xA000_000C)); // IO_REPARSE_TAG_SYMLINK
        assert!(!is_cloud_tag(0xA000_0003)); // IO_REPARSE_TAG_MOUNT_POINT
        assert!(!is_cloud_tag(0x8000_001B)); // IO_REPARSE_TAG_APPEXECLINK
        assert!(!is_cloud_tag(0x9000_001B));
        assert!(!is_cloud_tag(0));
    }

    #[test]
    fn link_and_local_flags() {
        let plain = FileInfo {
            attributes: 0x20,
            reparse_tag: 0,
        };
        assert!(!plain.is_link() && plain.content_is_local());
        let cloud = FileInfo {
            attributes: ATTR_REPARSE_POINT | ATTR_RECALL_ON_DATA_ACCESS,
            reparse_tag: 0x9000_601A,
        };
        assert!(!cloud.is_link() && !cloud.content_is_local());
        let junction = FileInfo {
            attributes: ATTR_REPARSE_POINT | ATTR_DIRECTORY,
            reparse_tag: 0xA000_0003,
        };
        assert!(junction.is_link() && junction.is_dir());
    }
}
