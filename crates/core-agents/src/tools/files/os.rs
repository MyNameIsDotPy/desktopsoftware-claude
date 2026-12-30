// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Operating system calls for the file tools: a move that never overwrites
//! and never copies, and the local calendar date of a timestamp.

use std::path::Path;

use crate::error::ToolError;

/// Moves or renames `from` to `to` on the same drive. Never replaces an
/// existing `to` and never falls back to copy-and-delete (Windows
/// `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING` or
/// `MOVEFILE_COPY_ALLOWED`).
#[cfg(windows)]
pub(super) fn move_no_replace(from: &Path, to: &Path) -> Result<(), ToolError> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};
    use windows::core::PCWSTR;

    const ERROR_FILE_EXISTS: i32 = 80;
    const ERROR_ALREADY_EXISTS: i32 = 183;
    const ERROR_NOT_SAME_DEVICE: i32 = 17;

    let wide =
        |path: &Path| -> Vec<u16> { path.as_os_str().encode_wide().chain(Some(0)).collect() };
    let (source, target) = (wide(from), wide(to));
    // SAFETY: both buffers are NUL-terminated and outlive the call.
    let result = unsafe {
        MoveFileExW(
            PCWSTR(source.as_ptr()),
            PCWSTR(target.as_ptr()),
            MOVE_FILE_FLAGS(0),
        )
    };
    result.map_err(|err| match err.code().0 & 0xFFFF {
        ERROR_FILE_EXISTS | ERROR_ALREADY_EXISTS => ToolError::Failed(format!(
            "Something is already at {}; nothing was overwritten.",
            to.display()
        )),
        ERROR_NOT_SAME_DEVICE => ToolError::Failed(format!(
            "{} and {} are on different drives; agents only move within one drive.",
            from.display(),
            to.display()
        )),
        _ => ToolError::Failed(format!(
            "Could not move {} to {}: {}",
            from.display(),
            to.display(),
            err.message()
        )),
    })
}

#[cfg(not(windows))]
pub(super) fn move_no_replace(from: &Path, to: &Path) -> Result<(), ToolError> {
    if std::fs::symlink_metadata(to).is_ok() {
        return Err(ToolError::Failed(format!(
            "Something is already at {}; nothing was overwritten.",
            to.display()
        )));
    }
    std::fs::rename(from, to).map_err(|err| ToolError::io(from, &err))
}

/// The local (year, month) of a Unix timestamp in milliseconds.
#[cfg(windows)]
pub(super) fn local_year_month(ms: i64) -> Option<(i32, u32)> {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};

    // 100 ns intervals since 1601-01-01.
    let ticks = u64::try_from(ms.checked_add(11_644_473_600_000)?)
        .ok()?
        .checked_mul(10_000)?;
    let file_time = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    // SAFETY: valid in and out pointers to local values.
    unsafe {
        FileTimeToSystemTime(&file_time, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
    }
    Some((i32::from(local.wYear), u32::from(local.wMonth)))
}

/// The UTC (year, month) of a Unix timestamp in milliseconds (no time zone
/// data off Windows).
#[cfg(not(windows))]
pub(super) fn local_year_month(ms: i64) -> Option<(i32, u32)> {
    // Howard Hinnant's civil-from-days.
    let days = ms.div_euclid(86_400_000);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    Some((i32::try_from(year).ok()?, u32::try_from(month).ok()?))
}
