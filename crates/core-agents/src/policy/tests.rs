// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Refusal tests for the path policy. They only use folders they create
//! under the system temp folder and remove them afterwards.

use super::*;

/// A temp folder removed on drop (links inside are removed first, without
/// following them).
struct TempRoot {
    path: PathBuf,
    links: Vec<PathBuf>,
}

impl TempRoot {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "core-agents-policy-{name}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&path).unwrap();
        let path = win::long_path(&path).unwrap();
        Self {
            path,
            links: Vec::new(),
        }
    }

    fn join(&self, rest: &str) -> PathBuf {
        self.path.join(rest)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        for link in &self.links {
            let _ = std::fs::remove_dir(link);
        }
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn policy(root: &TempRoot, access: Access) -> PathPolicy {
    PathPolicy::for_tests(vec![Root {
        path: root.path.clone(),
        access,
    }])
    .unwrap()
}

fn is_invalid(result: Result<PathBuf, PolicyError>) -> bool {
    matches!(result, Err(PolicyError::Invalid { .. }))
}

fn is_denied(result: Result<PathBuf, PolicyError>) -> bool {
    matches!(result, Err(PolicyError::Denied { .. }))
}

#[test]
fn allows_paths_inside_a_root() {
    let root = TempRoot::new("allow");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join(r"sub\a.txt"), b"x").unwrap();
    let p = policy(&root, Access::ReadWrite);
    assert_eq!(
        p.check_read(&root.join(r"sub\a.txt")).unwrap(),
        root.join(r"sub\a.txt")
    );
    assert_eq!(p.check_read(&root.path).unwrap(), root.path);
    assert!(p.check_write(&root.join(r"sub\a.txt")).is_ok());
    // `.` components are dropped.
    assert_eq!(
        p.check_read(&root.join(r"sub\.\a.txt")).unwrap(),
        root.join(r"sub\a.txt")
    );
}

#[test]
fn case_differences_are_allowed() {
    let root = TempRoot::new("case");
    std::fs::create_dir_all(root.join("Sub")).unwrap();
    let p = policy(&root, Access::ReadWrite);
    let upper = PathBuf::from(root.join(r"SUB\File.TXT").to_string_lossy().to_uppercase());
    let checked = p.check_write(&upper).unwrap();
    // The root part takes the root's own spelling.
    assert!(checked.starts_with(&root.path));
}

#[test]
fn nonexistent_target_under_existing_parent_may_be_written() {
    let root = TempRoot::new("new");
    std::fs::create_dir_all(root.join("sorted")).unwrap();
    let p = policy(&root, Access::ReadWrite);
    assert!(p.check_write(&root.join(r"sorted\new.txt")).is_ok());
    assert!(p.check_write(&root.join(r"not\yet\here.txt")).is_ok());
}

#[test]
fn parent_traversal_is_refused() {
    let root = TempRoot::new("dotdot");
    let p = policy(&root, Access::ReadWrite);
    assert!(is_invalid(p.check_read(&root.join(r"sub\..\..\x"))));
    assert!(is_invalid(p.check_read(&root.join(r"sub\..\a.txt"))));
}

#[test]
fn unc_device_and_verbatim_paths_are_refused() {
    let root = TempRoot::new("forms");
    let p = policy(&root, Access::ReadWrite);
    let inside = root.join("a.txt");
    let verbatim = PathBuf::from(format!(r"\\?\{}", inside.display()));
    let device = PathBuf::from(format!(r"\\.\{}", inside.display()));
    for path in [
        PathBuf::from(r"\\server\share\a.txt"),
        PathBuf::from(r"\\?\UNC\server\share\a.txt"),
        PathBuf::from("//server/share/a.txt"),
        verbatim,
        device,
        PathBuf::from(r"\\.\PhysicalDrive0"),
        PathBuf::from("relative\\a.txt"),
        PathBuf::from(r"\no\drive.txt"),
        PathBuf::from("C:drive-relative.txt"),
    ] {
        assert!(is_invalid(p.check_read(&path)), "{}", path.display());
    }
}

#[test]
fn odd_names_are_refused() {
    let root = TempRoot::new("names");
    let p = policy(&root, Access::ReadWrite);
    for name in [
        "a.txt:secret",
        "a.txt::$DATA",
        "trailing.",
        "trailing ",
        "NUL",
        "nul.txt",
        "COM1",
        "lpt9.log",
        "wild*.txt",
        "what?.txt",
        "pipe|name",
    ] {
        assert!(is_invalid(p.check_read(&root.join(name))), "{name}");
    }
    // Ordinary names that look similar are fine.
    for name in ["null.txt", "com10", "console.log", "a.b.txt"] {
        assert!(p.check_read(&root.join(name)).is_ok(), "{name}");
    }
}

#[test]
fn junction_inside_a_root_is_refused() {
    let mut root = TempRoot::new("junction");
    let target = TempRoot::new("junction-target");
    let link = root.join("link");
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(&target.path)
        .output()
        .unwrap();
    assert!(status.status.success(), "mklink /J failed: {status:?}");
    root.links.push(link.clone());
    let p = policy(&root, Access::ReadWrite);
    assert!(is_invalid(p.check_read(&link)));
    assert!(is_invalid(p.check_read(&link.join("file.txt"))));
    assert!(is_invalid(p.check_write(&link.join(r"new\file.txt"))));
}

#[test]
fn symlink_inside_a_root_is_refused() {
    let mut root = TempRoot::new("symlink");
    let target = TempRoot::new("symlink-target");
    let link = root.join("link");
    match std::os::windows::fs::symlink_dir(&target.path, &link) {
        Ok(()) => {}
        // ERROR_PRIVILEGE_NOT_HELD: symlinks need Developer Mode or admin.
        Err(err) if err.raw_os_error() == Some(1314) => {
            println!("skipped: creating symlinks needs Developer Mode here");
            return;
        }
        Err(err) => panic!("symlink_dir failed: {err}"),
    }
    root.links.push(link.clone());
    let p = policy(&root, Access::ReadWrite);
    assert!(is_invalid(p.check_read(&link)));
    assert!(is_invalid(p.check_read(&link.join("file.txt"))));
}

#[test]
fn short_names_are_refused() {
    let root = TempRoot::new("short");
    let long = root.join("A Long Folder Name For Testing");
    std::fs::create_dir_all(&long).unwrap();
    std::fs::write(long.join("file.txt"), b"x").unwrap();
    let p = policy(&root, Access::ReadWrite);
    assert!(p.check_read(&long.join("file.txt")).is_ok());
    // A `~` name that does not exist cannot be checked, so it is refused.
    assert!(is_invalid(p.check_write(&root.join(r"PROGRA~9\x.txt"))));
    let Some(short) = win::short_path(&long) else {
        println!("skipped: no short name available");
        return;
    };
    if normal_components(&short) == normal_components(&long) {
        println!("skipped: 8.3 names are disabled on this volume");
        return;
    }
    assert!(is_invalid(p.check_read(&short)));
    assert!(is_invalid(p.check_read(&short.join("file.txt"))));
}

#[test]
fn denied_folders_and_files_inside_a_root() {
    let root = TempRoot::new("denied");
    let p = policy(&root, Access::ReadWrite);
    for rest in [
        r"AppData\Roaming\x",
        r"user\.ssh\id_ed25519",
        r".SSH",
        r".gnupg\pubring.kbx",
        r".aws\credentials",
        r".azure\config",
        r".kube\config",
        r".docker\config.json",
        r".claude\settings.json",
        r".codex\auth.json",
        r".config\opencode\opencode.json",
        r".t3\x",
        r"Google\Chrome\User Data\Default\Cookies",
        r"Microsoft\Edge\User Data",
        r"BraveSoftware\Brave-Browser\User Data\x",
        r"Mozilla\Firefox\Profiles\abc.default\logins.json",
        r"Passwords.kdbx",
        r"certs\server.pem",
        r"certs\client.pfx",
        r"certs\client.p12",
        r"keys\id_rsa",
        r"keys\id_rsa.pub",
        r"keys\id_ed25519",
        r"proj\.env",
        r"proj\.env.local",
        r"proj\.ENV.Production",
    ] {
        assert!(is_denied(p.check_read(&root.join(rest))), "read {rest}");
        assert!(is_denied(p.check_write(&root.join(rest))), "write {rest}");
    }
    // Git internals: read yes, write no.
    assert!(p.check_read(&root.join(r"proj\.git\HEAD")).is_ok());
    assert!(is_denied(p.check_write(&root.join(r"proj\.git\HEAD"))));
    assert!(is_denied(p.check_write(&root.join(r"proj\.git"))));
    // `.env.example` may be read, not written.
    assert!(p.check_read(&root.join(r"proj\.env.example")).is_ok());
    assert!(is_denied(p.check_write(&root.join(r"proj\.env.example"))));
    // Look-alikes stay allowed.
    for rest in [
        r"proj\environment.md",
        r"proj\.envrc.md",
        r"Profiles\a",
        r"ssh\notes.txt",
    ] {
        assert!(p.check_read(&root.join(rest)).is_ok(), "{rest}");
    }
}

#[test]
fn denied_message_is_readable() {
    let root = TempRoot::new("message");
    let p = policy(&root, Access::ReadWrite);
    let err = p
        .check_read(&root.join(r".ssh\id_rsa"))
        .unwrap_err()
        .to_string();
    assert!(err.starts_with("Agents may not use "), "{err}");
    assert!(err.ends_with("it holds SSH keys."), "{err}");
}

#[test]
fn extra_denied_paths_inside_a_root() {
    let root = TempRoot::new("extra");
    let mut p = PathPolicy::new(Vec::new(), vec![root.join("AppOwnData")]).unwrap();
    p.check_root_denied = false;
    p.add_root(Root {
        path: root.path.clone(),
        access: Access::ReadWrite,
    })
    .unwrap();
    assert!(is_denied(
        p.check_read(&root.join(r"AppOwnData\agents.sqlite3"))
    ));
    assert!(is_denied(p.check_read(&root.join("appowndata"))));
    assert!(p.check_read(&root.join(r"AppOwnDataNot\x")).is_ok());
}

#[test]
fn outside_every_root_is_refused() {
    let root = TempRoot::new("inside");
    let other = TempRoot::new("outside");
    let p = policy(&root, Access::ReadWrite);
    assert!(matches!(
        p.check_read(&other.join("a.txt")),
        Err(PolicyError::OutsideRoots { .. })
    ));
    // A sibling that only shares the name prefix is outside too.
    let sibling = PathBuf::from(format!("{}-sibling", root.path.display()));
    assert!(matches!(
        p.check_read(&sibling),
        Err(PolicyError::OutsideRoots { .. })
    ));
    assert!(matches!(
        PathPolicy::default().check_read(&root.join("a.txt")),
        Err(PolicyError::OutsideRoots { .. })
    ));
}

#[test]
fn write_into_a_read_root_is_refused() {
    let root = TempRoot::new("readonly");
    let p = policy(&root, Access::Read);
    assert!(p.check_read(&root.join("a.txt")).is_ok());
    assert!(matches!(
        p.check_write(&root.join("a.txt")),
        Err(PolicyError::ReadOnly { .. })
    ));
}

#[test]
fn write_to_the_root_itself_is_refused() {
    let root = TempRoot::new("itself");
    let p = policy(&root, Access::ReadWrite);
    assert!(matches!(
        p.check_write(&root.path),
        Err(PolicyError::RootItself { .. })
    ));
    let trailing = PathBuf::from(format!("{}\\", root.path.display()));
    assert!(matches!(
        p.check_write(&trailing),
        Err(PolicyError::RootItself { .. })
    ));
}

#[test]
fn system_folders_are_refused() {
    // A drive root as a Read root: the checks below it must still refuse
    // the Windows folders. Nothing is read or written there.
    let drive = PathBuf::from(r"C:\");
    let p = PathPolicy::for_tests(vec![Root {
        path: drive,
        access: Access::Read,
    }])
    .unwrap();
    for path in [
        r"C:\Windows\System32\drivers\etc\hosts",
        r"C:\windows",
        r"C:\Program Files\App\app.exe",
        r"C:\Program Files (x86)\x",
        r"C:\ProgramData\x",
        r"C:\$Recycle.Bin\x",
        r"C:\System Volume Information",
    ] {
        assert!(is_denied(p.check_read(Path::new(path))), "{path}");
    }
    // A system folder cannot be a root.
    assert!(matches!(
        PathPolicy::new(
            vec![Root {
                path: PathBuf::from(r"C:\Windows\Temp"),
                access: Access::Read,
            }],
            Vec::new()
        ),
        Err(PolicyError::Denied { .. })
    ));
}

#[test]
fn roots_are_validated() {
    let root = TempRoot::new("roots");
    let file = root.join("file.txt");
    std::fs::write(&file, b"x").unwrap();
    let mut p = PathPolicy::for_tests(Vec::new()).unwrap();
    let rw = |path: PathBuf| Root {
        path,
        access: Access::ReadWrite,
    };
    assert!(p.add_root(rw(PathBuf::from("relative"))).is_err());
    assert!(p.add_root(rw(PathBuf::from(r"\\server\share"))).is_err());
    assert!(p.add_root(rw(root.join("missing"))).is_err());
    assert!(p.add_root(rw(file)).is_err());
    p.add_root(rw(root.path.clone())).unwrap();
    // Overlaps either way are refused.
    std::fs::create_dir_all(root.join("inner")).unwrap();
    assert!(matches!(
        p.add_root(rw(root.join("inner"))),
        Err(PolicyError::RootOverlap { .. })
    ));
    assert!(matches!(
        p.add_root(rw(root.path.clone())),
        Err(PolicyError::RootOverlap { .. })
    ));
    // The real constructor refuses roots on the denied list.
    for path in [
        r"C:\Users\someone\AppData\Local\x",
        r"C:\Users\someone\.ssh",
    ] {
        assert!(matches!(
            PathPolicy::new(vec![rw(PathBuf::from(path))], Vec::new()),
            Err(PolicyError::Denied { .. })
        ));
    }
}

#[test]
fn set_access_and_remove_root() {
    let root = TempRoot::new("access");
    let mut p = policy(&root, Access::Read);
    let upper = PathBuf::from(root.path.to_string_lossy().to_uppercase());
    p.set_access(&upper, Access::ReadWrite).unwrap();
    assert!(p.check_write(&root.join("a.txt")).is_ok());
    assert!(matches!(
        p.set_access(&root.join("sub"), Access::Read),
        Err(PolicyError::UnknownRoot { .. })
    ));
    let removed = p.remove_root(&root.path).unwrap();
    assert_eq!(removed.path, root.path);
    assert!(p.roots().is_empty());
    assert!(matches!(
        p.check_read(&root.join("a.txt")),
        Err(PolicyError::OutsideRoots { .. })
    ));
    assert!(matches!(
        p.remove_root(&root.path),
        Err(PolicyError::UnknownRoot { .. })
    ));
}

#[test]
fn settings_round_trip_and_skip_bad_roots() {
    let root = TempRoot::new("settings");
    let p = policy(&root, Access::Read);
    let json = serde_json::to_value(p.settings()).unwrap();
    assert_eq!(json["roots"][0]["access"], "read");
    let mut settings: PolicySettings = serde_json::from_value(json).unwrap();
    settings.roots.push(Root {
        path: root.join("gone"),
        access: Access::ReadWrite,
    });
    // A root that no longer exists is skipped and reported, not fatal.
    // (The temp root itself is usually under AppData, which the real
    // constructor refuses as a root, so it may be skipped too.)
    let (loaded, skipped) = PathPolicy::from_settings(settings, Vec::new()).unwrap();
    assert_eq!(loaded.roots().len() + skipped.len(), 2);
    assert!(skipped.iter().any(|s| s.name.ends_with("gone")));
    assert!(skipped.iter().all(|s| !s.reason.is_empty()));
}

#[test]
fn defaults_never_panic() {
    // Resolves the Known Folders only; nothing in them is read or written.
    let (p, skipped) = PathPolicy::with_defaults(Vec::new()).unwrap();
    assert_eq!(p.roots().len() + skipped.len(), 3);
    assert!(p.roots().iter().all(|r| r.access == Access::ReadWrite));
}
