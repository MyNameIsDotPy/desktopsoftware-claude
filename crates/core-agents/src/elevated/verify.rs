// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The checks each side makes of the other, as pure functions over
//! [`ProcessInfo`] so they are tested without real processes.
//!
//! - The app checks the **client** of its pipe ([`verify_client`]): it is
//!   the very process the app started with `runas`, it runs the app's own
//!   exe, it is elevated, and it runs as the same user.
//! - The helper checks the **server** of the pipe ([`verify_server`]): it is
//!   the helper's parent process, it runs the same exe, and as the same
//!   user. Then the nonce ([`nonce_matches`]) proves the server is the one
//!   that started this helper.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// What the checks need to know about one process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    /// Its process id.
    pub pid: u32,
    /// Its exe, as `QueryFullProcessImageNameW` gives it.
    pub image: PathBuf,
    /// Whether its token is elevated.
    pub elevated: bool,
    /// Its user's SID (`S-1-5-21-...`).
    pub user_sid: String,
}

/// Whether two exe paths name the same file as Windows compares them:
/// ignoring case and a `\\?\` prefix.
pub fn same_image(a: &Path, b: &Path) -> bool {
    fn plain(p: &Path) -> String {
        let s = p.to_string_lossy();
        s.strip_prefix(r"\\?\")
            .unwrap_or(&s)
            .replace('/', "\\")
            .to_lowercase()
    }
    let (a, b) = (plain(a), plain(b));
    !a.is_empty() && a == b
}

/// The app's check of the process that connected to its pipe.
///
/// `launched` is the process id `ShellExecuteExW` returned, `me` the app
/// itself, `client` what `GetNamedPipeClientProcessId` led to.
pub fn verify_client(launched: u32, me: &ProcessInfo, client: &ProcessInfo) -> Result<(), String> {
    if client.pid != launched {
        return Err(format!(
            "A different program (process {}) connected instead of the elevated helper (process {launched}).",
            client.pid
        ));
    }
    if !same_image(&client.image, &me.image) {
        return Err(format!(
            "The program that connected is {}, not this app.",
            client.image.display()
        ));
    }
    if client.user_sid != me.user_sid {
        return Err("The elevated helper runs as another Windows user.".into());
    }
    if !client.elevated {
        return Err("The elevated helper does not have administrator rights.".into());
    }
    Ok(())
}

/// The helper's check of the process that serves its pipe.
///
/// `parent` is the helper's parent process id, `me` the helper itself,
/// `server` what `GetNamedPipeServerProcessId` led to.
pub fn verify_server(parent: u32, me: &ProcessInfo, server: &ProcessInfo) -> Result<(), String> {
    if server.pid != parent {
        return Err(format!(
            "The pipe belongs to process {}, not to the app that started the helper (process {parent}).",
            server.pid
        ));
    }
    if !same_image(&server.image, &me.image) {
        return Err(format!(
            "The pipe belongs to {}, not to this app.",
            server.image.display()
        ));
    }
    if server.user_sid != me.user_sid {
        return Err("The pipe belongs to another Windows user.".into());
    }
    Ok(())
}

/// Lower-case hex of `bytes`.
pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The bytes of lower-case or upper-case hex `text`; `None` if it is not
/// hex of even length.
pub fn from_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

/// Length of the nonce in bytes.
pub const NONCE_LEN: usize = 32;

/// SHA-256 of `nonce`, lower-case hex: what goes on the helper's command
/// line (the nonce itself only goes over the pipe).
pub fn nonce_hash(nonce: &[u8]) -> String {
    to_hex(&Sha256::digest(nonce))
}

/// Whether `nonce_hex` (from `Hello`) is a [`NONCE_LEN`]-byte nonce whose
/// SHA-256 is `expected_hash` (from the command line). Compared in constant
/// time.
pub fn nonce_matches(nonce_hex: &str, expected_hash: &str) -> bool {
    let Some(nonce) = from_hex(nonce_hex).filter(|n| n.len() == NONCE_LEN) else {
        return false;
    };
    let Some(expected) = from_hex(expected_hash).filter(|h| h.len() == 32) else {
        return false;
    };
    let actual = Sha256::digest(&nonce);
    actual.as_slice().ct_eq(&expected).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = r"C:\Program Files\Utility\windows-all-in-one-utility.exe";
    const SID: &str = "S-1-5-21-1-2-3-1001";

    fn info(pid: u32, image: &str, elevated: bool, sid: &str) -> ProcessInfo {
        ProcessInfo {
            pid,
            image: image.into(),
            elevated,
            user_sid: sid.into(),
        }
    }

    #[test]
    fn image_paths_compare_like_windows() {
        assert!(same_image(Path::new(EXE), Path::new(&EXE.to_uppercase())));
        assert!(same_image(
            Path::new(EXE),
            Path::new(&format!(r"\\?\{EXE}"))
        ));
        assert!(!same_image(
            Path::new(EXE),
            Path::new(r"C:\Users\me\Downloads\windows-all-in-one-utility.exe")
        ));
        assert!(!same_image(Path::new(""), Path::new("")));
    }

    #[test]
    fn the_client_must_be_the_launched_elevated_app() {
        let me = info(10, EXE, false, SID);
        assert!(verify_client(20, &me, &info(20, EXE, true, SID)).is_ok());
        // Someone else won the race to connect.
        let err = verify_client(20, &me, &info(21, EXE, true, SID)).unwrap_err();
        assert!(err.contains("different program"), "{err}");
        // Another exe (a copy elsewhere counts as another exe).
        let err = verify_client(
            20,
            &me,
            &info(
                20,
                r"C:\Users\me\evil\windows-all-in-one-utility.exe",
                true,
                SID,
            ),
        )
        .unwrap_err();
        assert!(err.contains("not this app"), "{err}");
        // Not elevated (e.g. a copy started without runas).
        let err = verify_client(20, &me, &info(20, EXE, false, SID)).unwrap_err();
        assert!(err.contains("administrator"), "{err}");
        // Elevated as another user (over-the-shoulder credentials).
        let err = verify_client(20, &me, &info(20, EXE, true, "S-1-5-21-1-2-3-500")).unwrap_err();
        assert!(err.contains("another Windows user"), "{err}");
    }

    #[test]
    fn the_server_must_be_the_parent_app() {
        let me = info(20, EXE, true, SID);
        assert!(verify_server(10, &me, &info(10, EXE, false, SID)).is_ok());
        // The app may itself run as administrator.
        assert!(verify_server(10, &me, &info(10, EXE, true, SID)).is_ok());
        assert!(verify_server(10, &me, &info(11, EXE, false, SID)).is_err());
        assert!(verify_server(10, &me, &info(10, r"C:\x\other.exe", false, SID)).is_err());
        assert!(verify_server(10, &me, &info(10, EXE, false, "S-1-5-18")).is_err());
    }

    #[test]
    fn hex_round_trips() {
        assert_eq!(to_hex(&[0, 1, 0xab, 0xff]), "0001abff");
        assert_eq!(from_hex("0001abff"), Some(vec![0, 1, 0xab, 0xff]));
        assert_eq!(from_hex("0001ABFF"), Some(vec![0, 1, 0xab, 0xff]));
        assert_eq!(from_hex("abc"), None);
        assert_eq!(from_hex("zz"), None);
        assert_eq!(from_hex("é1"), None);
    }

    #[test]
    fn nonce_hash_verification() {
        let nonce = [7u8; NONCE_LEN];
        let hash = nonce_hash(&nonce);
        assert_eq!(hash.len(), 64);
        assert!(nonce_matches(&to_hex(&nonce), &hash));
        assert!(nonce_matches(&to_hex(&nonce), &hash.to_uppercase()));
        // Another nonce.
        assert!(!nonce_matches(&to_hex(&[8u8; NONCE_LEN]), &hash));
        // The hash itself sent as the nonce (someone who read the command line).
        assert!(!nonce_matches(&hash, &hash));
        // Wrong lengths and junk.
        assert!(!nonce_matches(&to_hex(&[7u8; 16]), &nonce_hash(&[7u8; 16])));
        assert!(!nonce_matches("", &hash));
        assert!(!nonce_matches(&to_hex(&nonce), "1234"));
        assert!(!nonce_matches(
            "not hex at all, not hex at all, not hex at all, not hex at all!",
            &hash
        ));
    }
}
