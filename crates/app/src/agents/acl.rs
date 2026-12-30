// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! A user-only ACL for secret files (the MCP token, security.md).
//!
//! [`restrict_to_current_user`] gives a file a protected DACL (nothing
//! inherited from its folder) with one entry: full control for the user
//! the app runs as. This holds in every install mode, portable copies
//! included, whose data folder may be readable by others.

use std::path::Path;

/// Makes `path` readable and writable by the current user only.
#[cfg(windows)]
pub fn restrict_to_current_user(path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;

    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{
        EXPLICIT_ACCESS_W, NO_MULTIPLE_TRUSTEE, SE_FILE_OBJECT, SET_ACCESS, SetEntriesInAclW,
        SetNamedSecurityInfoW, TRUSTEE_IS_SID, TRUSTEE_IS_USER, TRUSTEE_W,
    };
    use windows::Win32::Security::{
        ACL, DACL_SECURITY_INFORMATION, NO_INHERITANCE, PROTECTED_DACL_SECURITY_INFORMATION,
    };
    use windows::core::{PCWSTR, PWSTR};

    let user = CurrentUser::get()?;
    let access = EXPLICIT_ACCESS_W {
        grfAccessPermissions: FILE_ALL_ACCESS,
        grfAccessMode: SET_ACCESS,
        grfInheritance: NO_INHERITANCE,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: std::ptr::null_mut(),
            MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_USER,
            ptstrName: PWSTR(user.sid().0.cast()),
        },
    };
    let mut acl: *mut ACL = std::ptr::null_mut();
    // SAFETY: `access` points at the SID kept alive by `user`; `acl` is
    // allocated by the call and freed below.
    let made = unsafe { SetEntriesInAclW(Some(&[access]), None, &mut acl) };
    if made.is_err() {
        return Err(format!(
            "the access list could not be built (error {})",
            made.0
        ));
    }
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `wide` is a NUL-terminated path; `acl` is a valid ACL.
    let set = unsafe {
        SetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(acl),
            None,
        )
    };
    // SAFETY: allocated by SetEntriesInAclW with LocalAlloc.
    unsafe {
        LocalFree(Some(HLOCAL(acl.cast())));
    }
    if set.is_err() {
        return Err(format!(
            "the access list could not be set (error {})",
            set.0
        ));
    }
    Ok(())
}

/// Elsewhere there is nothing to do (the app is Windows-only).
#[cfg(not(windows))]
pub fn restrict_to_current_user(_path: &Path) -> Result<(), String> {
    Ok(())
}

/// Full control of a file (`FILE_ALL_ACCESS`).
#[cfg(windows)]
const FILE_ALL_ACCESS: u32 = 0x001F_01FF;

/// The current process's user SID, in a buffer that keeps it alive.
#[cfg(windows)]
struct CurrentUser {
    buffer: Vec<u64>,
}

#[cfg(windows)]
impl CurrentUser {
    fn get() -> Result<Self, String> {
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TokenUser};
        use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

        let mut token = HANDLE::default();
        // SAFETY: the pseudo handle of this process; `token` is closed below.
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
            .map_err(|error| format!("the user could not be found: {error}"))?;
        let mut needed = 0u32;
        // SAFETY: a size query with no buffer; it fails with the size needed.
        let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut needed) };
        let mut buffer = vec![0u64; (needed as usize).div_ceil(8).max(1)];
        // SAFETY: `buffer` holds at least `needed` bytes, 8-byte aligned.
        let read = unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                Some(buffer.as_mut_ptr().cast()),
                needed,
                &mut needed,
            )
        };
        // SAFETY: opened above.
        unsafe {
            let _ = CloseHandle(token);
        }
        read.map_err(|error| format!("the user could not be found: {error}"))?;
        Ok(Self { buffer })
    }

    fn sid(&self) -> windows::Win32::Security::PSID {
        // SAFETY: the buffer starts with the TOKEN_USER the call wrote; the
        // SID it points to lives inside the same buffer.
        unsafe {
            (*self
                .buffer
                .as_ptr()
                .cast::<windows::Win32::Security::TOKEN_USER>())
            .User
            .Sid
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::os::windows::ffi::OsStrExt;

    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
    use windows::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
        DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetAclInformation, PSECURITY_DESCRIPTOR, PSID,
    };
    use windows::core::PCWSTR;

    use super::*;

    #[test]
    fn the_file_gets_exactly_one_entry_for_the_current_user() {
        let folder = std::env::temp_dir().join(format!("app-agents-acl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("secret.token");
        std::fs::write(&file, "x").unwrap();
        restrict_to_current_user(&file).unwrap();

        let wide: Vec<u16> = file
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: valid path; the descriptor is freed below.
        let got = unsafe {
            GetNamedSecurityInfoW(
                PCWSTR(wide.as_ptr()),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                None,
                None,
                Some(&mut dacl),
                None,
                &mut descriptor,
            )
        };
        assert!(got.is_ok(), "GetNamedSecurityInfoW: {}", got.0);
        assert!(!dacl.is_null());
        let mut size = ACL_SIZE_INFORMATION::default();
        // SAFETY: `dacl` points into `descriptor`.
        unsafe {
            GetAclInformation(
                dacl,
                (&mut size as *mut ACL_SIZE_INFORMATION).cast(),
                std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
        }
        .unwrap();
        assert_eq!(size.AceCount, 1, "exactly one entry, nothing inherited");
        let mut ace: *mut core::ffi::c_void = std::ptr::null_mut();
        // SAFETY: index 0 exists.
        unsafe { GetAce(dacl, 0, &mut ace) }.unwrap();
        let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
        // SAFETY: an access-allowed ACE (type 0) as set above.
        let (kind, mask, sid) = unsafe {
            (
                (*ace).Header.AceType,
                (*ace).Mask,
                PSID(std::ptr::addr_of_mut!((*ace).SidStart).cast()),
            )
        };
        assert_eq!(kind, 0, "access allowed");
        assert_eq!(mask, FILE_ALL_ACCESS);
        let user = CurrentUser::get().unwrap();
        // SAFETY: both SIDs are valid while `user` and `descriptor` live.
        assert!(unsafe { EqualSid(sid, user.sid()) }.is_ok());
        // SAFETY: allocated by GetNamedSecurityInfoW.
        unsafe {
            LocalFree(Some(HLOCAL(descriptor.0)));
        }
        // Still readable and replaceable by the user.
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "x");
        std::fs::remove_dir_all(folder).unwrap();
    }
}
