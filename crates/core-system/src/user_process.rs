// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Starting other programs with the signed-in user's ordinary rights.
//!
//! Children inherit the rights of their parent, so a program started by the
//! elevated app would silently run as administrator. For programs that live
//! where any process of the user can change them, that would be a way around
//! UAC. They are therefore created as children of Explorer, which always has
//! the user's ordinary rights.
//!
//! [`spawn_piped`] does the same for programs whose input and output the
//! app reads (the agent runners, ADR-012): stdin, stdout and stderr are
//! anonymous pipes, there is no console window, and the whole process tree
//! is in a Job Object that ends it when the [`PipedChild`] is dropped.
//!
//! **Pipes for a child of Explorer.** With
//! `PROC_THREAD_ATTRIBUTE_PARENT_PROCESS`, a new process inherits handles
//! from the *given parent*, not from the caller, so pipe handles of this
//! process would mean nothing in the child. The child's pipe ends are
//! therefore duplicated *into Explorer* first (inheritable), named there in
//! `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` (so the child inherits those three
//! handles and none of Explorer's own) and in `STARTUPINFO`'s std handles,
//! and closed in Explorer right after `CreateProcessW` with
//! `DUPLICATE_CLOSE_SOURCE`. The child is created suspended, checked to
//! have ordinary rights, put in the Job Object, then resumed, so nothing it
//! starts can escape the job. Nothing of the elevated process is exposed
//! beyond the three pipe ends, which carry only the run's own input and
//! output; a process able to read them while they sit in Explorer could
//! already read the de-elevated child itself.

use std::ffi::OsString;
use std::fs::File;
use std::path::Path;

/// A program started by [`spawn`].
#[derive(Debug)]
pub struct UserProcess(imp::Child);

impl UserProcess {
    /// Waits for the program to end; its exit code, or `None` on timeout.
    pub fn wait(&self, timeout_ms: u32) -> Option<u32> {
        self.0.wait(timeout_ms)
    }
}

/// Starts `exe` without administrator rights, whether or not this process has
/// them. `args` may contain spaces, but no quotes and no backslash at the end.
pub fn spawn(exe: &Path, args: &[&str]) -> Result<UserProcess, String> {
    if !exe.is_absolute()
        || args
            .iter()
            .any(|arg| arg.contains('"') || arg.ends_with('\\'))
    {
        return Err("invalid program or arguments".to_owned());
    }
    imp::spawn(exe, args, imp::sheds_rights()).map(UserProcess)
}

/// Whether process `pid` has administrator rights it should not have: always
/// false when UAC is off, because every program has them then.
pub fn unexpectedly_elevated(pid: u32) -> bool {
    imp::unexpectedly_elevated(pid)
}

/// Whether this process has administrator rights that a program it starts
/// must not inherit (elevated with UAC on). Unknown counts as yes.
pub fn sheds_rights() -> bool {
    imp::sheds_rights()
}

/// Whether a program can be started as a child of Explorer right now
/// (Explorer runs, with ordinary rights, as the same user as this
/// process); otherwise a readable reason.
pub fn check_explorer_parent() -> Result<(), String> {
    imp::check_explorer_parent()
}

/// What [`spawn_piped`] starts.
#[derive(Debug, Clone, Copy)]
pub struct PipedCommand<'a> {
    /// The program: an absolute path to an `.exe` (batch files are refused:
    /// `cmd.exe` would re-parse their arguments).
    pub program: &'a Path,
    /// The arguments; any text without NUL (quoted as the C runtime parses
    /// them).
    pub args: &'a [OsString],
    /// The working folder.
    pub cwd: &'a Path,
    /// The complete environment of the child (nothing else is inherited).
    pub env: &'a [(OsString, OsString)],
    /// Start it as a child of Explorer, with the user's ordinary rights.
    pub from_explorer: bool,
}

/// A program started by [`spawn_piped`]. Dropping it ends the whole tree.
#[derive(Debug)]
pub struct PipedChild {
    inner: imp::PipedChild,
    stdin: Option<File>,
    stdout: Option<File>,
    stderr: Option<File>,
}

impl PipedChild {
    /// The child's process id.
    pub fn pid(&self) -> u32 {
        self.inner.pid()
    }

    /// The write end of the child's stdin (once).
    pub fn take_stdin(&mut self) -> Option<File> {
        self.stdin.take()
    }

    /// The read end of the child's stdout (once).
    pub fn take_stdout(&mut self) -> Option<File> {
        self.stdout.take()
    }

    /// The read end of the child's stderr (once).
    pub fn take_stderr(&mut self) -> Option<File> {
        self.stderr.take()
    }

    /// Waits up to `timeout_ms` for the child to end; its exit code, or
    /// `None` while it runs.
    pub fn wait(&self, timeout_ms: u32) -> Option<u32> {
        self.inner.wait(timeout_ms)
    }

    /// Ends the child and everything it started (the Job Object).
    pub fn kill_tree(&self) {
        self.inner.kill_tree();
    }
}

/// Whether `program` is a batch file, whose arguments `cmd.exe` would parse
/// again with other rules (CVE-2024-24576 class).
pub fn is_batch_file(program: &Path) -> bool {
    program.extension().is_some_and(|ext| {
        let ext = ext.to_string_lossy().to_ascii_lowercase();
        ext == "bat" || ext == "cmd"
    })
}

/// Checks `command` before anything is created.
fn validate(command: &PipedCommand<'_>) -> Result<(), String> {
    if !command.program.is_absolute() {
        return Err("The program path must be absolute.".to_owned());
    }
    if is_batch_file(command.program) {
        return Err(format!(
            "{} is a batch file, which can't be started safely with these arguments.",
            command.program.display()
        ));
    }
    let has_nul = |text: &std::ffi::OsStr| text.to_string_lossy().contains('\0');
    if command.args.iter().any(|arg| has_nul(arg)) {
        return Err("An argument contains a NUL character.".to_owned());
    }
    for (name, value) in command.env {
        let text = name.to_string_lossy();
        // Windows' hidden per-drive folders (`=C:`) start with `=`.
        if text.is_empty() || text[1..].contains('=') || has_nul(name) || has_nul(value) {
            return Err(format!(
                "The environment variable name \"{text}\" is not valid."
            ));
        }
    }
    Ok(())
}

/// Starts a program with piped stdin, stdout and stderr, no console window,
/// its whole process tree in a Job Object with `KILL_ON_JOB_CLOSE`, and,
/// with `from_explorer`, as a child of Explorer with the user's ordinary
/// rights (see the module documentation).
pub fn spawn_piped(command: &PipedCommand<'_>) -> Result<PipedChild, String> {
    validate(command)?;
    let (inner, [stdin, stdout, stderr]) = imp::spawn_piped(command)?;
    Ok(PipedChild {
        inner,
        stdin: Some(stdin),
        stdout: Some(stdout),
        stderr: Some(stderr),
    })
}

/// Appends `arg` to a Windows command line, quoted so that
/// `CommandLineToArgvW` and the C runtime read it back exactly (the rules
/// Rust's standard library uses).
pub fn append_quoted(line: &mut Vec<u16>, arg: &[u16]) {
    const QUOTE: u16 = b'"' as u16;
    const SLASH: u16 = b'\\' as u16;
    let quote = arg.is_empty() || arg.iter().any(|&c| c == b' ' as u16 || c == b'\t' as u16);
    if quote {
        line.push(QUOTE);
    }
    let mut slashes = 0usize;
    for &c in arg {
        if c == SLASH {
            slashes += 1;
        } else {
            if c == QUOTE {
                // Every backslash before a quote is doubled, plus one for
                // the quote itself.
                line.extend(std::iter::repeat_n(SLASH, slashes + 1));
            }
            slashes = 0;
        }
        line.push(c);
    }
    if quote {
        line.extend(std::iter::repeat_n(SLASH, slashes));
        line.push(QUOTE);
    }
}

#[cfg(windows)]
mod imp {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use std::path::Path;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::{
        CloseHandle, DUPLICATE_CLOSE_SOURCE, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE,
        HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Security::{
        EqualSid, GetTokenInformation, TOKEN_ELEVATION, TOKEN_ELEVATION_TYPE, TOKEN_QUERY,
        TOKEN_USER, TokenElevation, TokenElevationType, TokenElevationTypeDefault, TokenUser,
    };
    use windows_sys::Win32::System::Environment::{
        CreateEnvironmentBlock, DestroyEnvironmentBlock,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::{
        CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
        DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
        GetExitCodeProcess, InitializeProcThreadAttributeList, OpenProcess, OpenProcessToken,
        PROC_THREAD_ATTRIBUTE_PARENT_PROCESS, PROCESS_CREATE_PROCESS, PROCESS_INFORMATION,
        PROCESS_QUERY_LIMITED_INFORMATION, STARTUPINFOEXW, STARTUPINFOW, UpdateProcThreadAttribute,
        WaitForSingleObject,
    };
    use windows_sys::Win32::System::Threading::{
        CREATE_SUSPENDED, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_DUP_HANDLE, ResumeThread,
        STARTF_USESTDHANDLES, TerminateProcess,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};

    /// Closes the handle when dropped.
    #[derive(Debug)]
    struct Owned(HANDLE);

    impl Owned {
        fn new(handle: HANDLE) -> Option<Self> {
            (!handle.is_null()).then_some(Self(handle))
        }
    }

    impl Drop for Owned {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }

    #[derive(Debug)]
    pub struct Child(Owned);

    impl Child {
        pub fn wait(&self, timeout_ms: u32) -> Option<u32> {
            unsafe {
                if WaitForSingleObject(self.0.0, timeout_ms) != WAIT_OBJECT_0 {
                    return None;
                }
                let mut code = 0;
                (GetExitCodeProcess(self.0.0, &mut code) != 0).then_some(code)
            }
        }
    }

    fn token_of(process: HANDLE) -> Option<Owned> {
        let mut token = null_mut();
        let ok = unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) };
        if ok == 0 { None } else { Owned::new(token) }
    }

    fn elevated(token: &Owned) -> Option<bool> {
        let mut info = TOKEN_ELEVATION::default();
        let mut returned = 0;
        let ok = unsafe {
            GetTokenInformation(
                token.0,
                TokenElevation,
                (&raw mut info).cast(),
                size_of::<TOKEN_ELEVATION>() as u32,
                &mut returned,
            )
        };
        (ok != 0).then_some(info.TokenIsElevated != 0)
    }

    /// True when the token is not one half of a UAC pair: UAC is off, or this
    /// is the built-in Administrator. There are no lesser rights to go to.
    fn has_no_counterpart(token: &Owned) -> bool {
        let mut kind: TOKEN_ELEVATION_TYPE = 0;
        let mut returned = 0;
        let ok = unsafe {
            GetTokenInformation(
                token.0,
                TokenElevationType,
                (&raw mut kind).cast(),
                size_of::<TOKEN_ELEVATION_TYPE>() as u32,
                &mut returned,
            )
        };
        ok != 0 && kind == TokenElevationTypeDefault
    }

    /// The TOKEN_USER structure, in a buffer aligned for it.
    fn user_of(token: &Owned) -> Option<Vec<u64>> {
        let mut size = 0;
        unsafe {
            GetTokenInformation(token.0, TokenUser, null_mut(), 0, &mut size);
            let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
            let ok = GetTokenInformation(
                token.0,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                size,
                &mut size,
            );
            (ok != 0).then_some(buffer)
        }
    }

    fn same_user(a: &Owned, b: &Owned) -> bool {
        let (Some(a), Some(b)) = (user_of(a), user_of(b)) else {
            return false;
        };
        unsafe {
            let a = &*a.as_ptr().cast::<TOKEN_USER>();
            let b = &*b.as_ptr().cast::<TOKEN_USER>();
            EqualSid(a.User.Sid, b.User.Sid) != 0
        }
    }

    /// Whether this process has rights that a child must not inherit.
    pub fn sheds_rights() -> bool {
        // Unknown counts as elevated: the safe assumption.
        token_of(unsafe { GetCurrentProcess() })
            .is_none_or(|token| elevated(&token).unwrap_or(true) && !has_no_counterpart(&token))
    }

    pub fn unexpectedly_elevated(pid: u32) -> bool {
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        let Some(process) = Owned::new(process) else {
            return false;
        };
        match token_of(process.0) {
            Some(token) => elevated(&token) == Some(true) && !has_no_counterpart(&token),
            // Windows refuses this question only about processes above us.
            None => true,
        }
    }

    /// Explorer, with the right to create children for it.
    fn explorer() -> Result<Owned, String> {
        explorer_with(PROCESS_CREATE_PROCESS | PROCESS_QUERY_LIMITED_INFORMATION)
    }

    fn explorer_with(access: u32) -> Result<Owned, String> {
        unsafe {
            let mut pid = 0;
            GetWindowThreadProcessId(GetShellWindow(), &mut pid);
            if pid == 0 {
                return Err("Windows Explorer isn't running".to_owned());
            }
            Owned::new(OpenProcess(access, 0, pid)).ok_or_else(last_error)
        }
    }

    /// Checks that Explorer may be the parent: ordinary rights, same user.
    fn check_parent(parent: &Owned) -> Result<(), String> {
        let parent_token = token_of(parent.0).ok_or_else(last_error)?;
        let own_token = token_of(unsafe { GetCurrentProcess() }).ok_or_else(last_error)?;
        if elevated(&parent_token) != Some(false) {
            return Err("Windows Explorer itself runs as administrator".to_owned());
        }
        // Folders and settings would belong to somebody else otherwise.
        if !same_user(&parent_token, &own_token) {
            return Err(
                "the app runs as a different user than the desktop; start it normally first"
                    .to_owned(),
            );
        }
        Ok(())
    }

    pub fn check_explorer_parent() -> Result<(), String> {
        check_parent(&explorer_with(
            PROCESS_CREATE_PROCESS | PROCESS_DUP_HANDLE | PROCESS_QUERY_LIMITED_INFORMATION,
        )?)
    }

    // ------------------------------------------------------------ piped

    /// A Job Object that ends every process in it when it is closed.
    #[derive(Debug)]
    struct Job(Owned);

    impl Job {
        fn new() -> Result<Self, String> {
            let job = Owned::new(unsafe { CreateJobObjectW(null(), null()) })
                .map(Job)
                .ok_or_else(last_error)?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = unsafe {
                SetInformationJobObject(
                    job.0.0,
                    JobObjectExtendedLimitInformation,
                    (&raw const info).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if ok == 0 {
                return Err(last_error());
            }
            Ok(job)
        }
    }

    /// The process and the job holding its tree (closed last: the job
    /// handle closing ends the tree).
    #[derive(Debug)]
    pub struct PipedChild {
        process: Owned,
        pid: u32,
        job: Job,
    }

    // SAFETY: process and job handles may be used and closed from any thread.
    unsafe impl Send for PipedChild {}
    unsafe impl Sync for PipedChild {}

    impl PipedChild {
        pub fn pid(&self) -> u32 {
            self.pid
        }

        pub fn wait(&self, timeout_ms: u32) -> Option<u32> {
            unsafe {
                if WaitForSingleObject(self.process.0, timeout_ms) != WAIT_OBJECT_0 {
                    return None;
                }
                let mut code = 0;
                (GetExitCodeProcess(self.process.0, &mut code) != 0).then_some(code)
            }
        }

        pub fn kill_tree(&self) {
            unsafe { TerminateJobObject(self.job.0.0, 1) };
        }
    }

    /// One anonymous pipe: (read end, write end), neither inheritable.
    fn pipe() -> Result<(Owned, Owned), String> {
        let (mut read, mut write) = (null_mut(), null_mut());
        if unsafe { CreatePipe(&mut read, &mut write, null(), 0) } == 0 {
            return Err(last_error());
        }
        Ok((Owned(read), Owned(write)))
    }

    /// The environment as a block: `NAME=value\0...\0`, sorted by name
    /// without regard to case, as Windows expects.
    fn environment_block(env: &[(OsString, OsString)]) -> Vec<u16> {
        let mut pairs: Vec<&(OsString, OsString)> = env.iter().collect();
        pairs.sort_by_cached_key(|(name, _)| name.to_string_lossy().to_uppercase());
        let mut block = Vec::new();
        for (name, value) in pairs {
            block.extend(name.encode_wide());
            block.push(b'=' as u16);
            block.extend(value.encode_wide());
            block.push(0);
        }
        if block.is_empty() {
            block.push(0);
        }
        block.push(0);
        block
    }

    /// The child's ends of the pipes, valid in the process that will be
    /// its parent. Closes them there when dropped.
    struct ChildEnds {
        /// Where the handles live (Explorer), or `None` for this process.
        owner: Option<HANDLE>,
        handles: [HANDLE; 3],
    }

    impl Drop for ChildEnds {
        fn drop(&mut self) {
            for handle in self.handles {
                if handle.is_null() {
                    continue;
                }
                unsafe {
                    match self.owner {
                        // Closes the handle inside Explorer.
                        Some(owner) => {
                            DuplicateHandle(
                                owner,
                                handle,
                                null_mut(),
                                null_mut(),
                                0,
                                0,
                                DUPLICATE_CLOSE_SOURCE,
                            );
                        }
                        None => {
                            CloseHandle(handle);
                        }
                    }
                }
            }
        }
    }

    /// Hands the child's ends to the future parent, inheritable there.
    fn child_ends(ends: [Owned; 3], parent: Option<&Owned>) -> Result<ChildEnds, String> {
        let mut out = ChildEnds {
            owner: parent.map(|p| p.0),
            handles: [null_mut(); 3],
        };
        for (slot, end) in out.handles.iter_mut().zip(ends) {
            unsafe {
                match parent {
                    Some(parent) => {
                        let mut target = null_mut();
                        if DuplicateHandle(
                            GetCurrentProcess(),
                            end.0,
                            parent.0,
                            &mut target,
                            0,
                            1,
                            DUPLICATE_SAME_ACCESS,
                        ) == 0
                        {
                            return Err(last_error());
                        }
                        *slot = target;
                        // `end` (this process's copy) is closed here.
                    }
                    None => {
                        if SetHandleInformation(end.0, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT)
                            == 0
                        {
                            return Err(last_error());
                        }
                        *slot = end.0;
                        std::mem::forget(end);
                    }
                }
            }
        }
        Ok(out)
    }

    pub fn spawn_piped(
        command: &super::PipedCommand<'_>,
    ) -> Result<(PipedChild, [std::fs::File; 3]), String> {
        let program = wide(command.program.as_os_str());
        let mut line = Vec::new();
        line.push(b'"' as u16);
        line.extend(command.program.as_os_str().encode_wide());
        line.push(b'"' as u16);
        for arg in command.args {
            line.push(b' ' as u16);
            super::append_quoted(&mut line, &arg.encode_wide().collect::<Vec<_>>());
        }
        line.push(0);
        let environment = environment_block(command.env);
        let folder = wide(command.cwd.as_os_str());

        let parent = if command.from_explorer {
            let parent = explorer_with(
                PROCESS_CREATE_PROCESS | PROCESS_DUP_HANDLE | PROCESS_QUERY_LIMITED_INFORMATION,
            )?;
            check_parent(&parent)?;
            Some(parent)
        } else {
            None
        };

        let (stdin_read, stdin_write) = pipe()?;
        let (stdout_read, stdout_write) = pipe()?;
        let (stderr_read, stderr_write) = pipe()?;
        let ends = child_ends([stdin_read, stdout_write, stderr_write], parent.as_ref())?;

        let job = Job::new()?;
        let attributes = if parent.is_some() { 2 } else { 1 };
        let mut info = PROCESS_INFORMATION::default();
        let created = unsafe {
            let mut size = 0;
            InitializeProcThreadAttributeList(null_mut(), attributes, 0, &mut size);
            let mut buffer = vec![0u64; size.div_ceil(8)];
            let list = buffer.as_mut_ptr().cast();
            if InitializeProcThreadAttributeList(list, attributes, 0, &mut size) == 0 {
                return Err(last_error());
            }
            let mut ok = UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                ends.handles.as_ptr().cast(),
                size_of::<[HANDLE; 3]>(),
                null_mut(),
                null(),
            ) != 0;
            if let (true, Some(parent)) = (ok, parent.as_ref()) {
                ok = UpdateProcThreadAttribute(
                    list,
                    0,
                    PROC_THREAD_ATTRIBUTE_PARENT_PROCESS as usize,
                    (&raw const parent.0).cast(),
                    size_of::<HANDLE>(),
                    null_mut(),
                    null(),
                ) != 0;
            }
            let result = if ok {
                let mut startup = STARTUPINFOEXW::default();
                startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
                startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
                startup.StartupInfo.hStdInput = ends.handles[0];
                startup.StartupInfo.hStdOutput = ends.handles[1];
                startup.StartupInfo.hStdError = ends.handles[2];
                startup.lpAttributeList = list;
                let ok = CreateProcessW(
                    program.as_ptr(),
                    line.as_mut_ptr(),
                    null(),
                    null(),
                    1,
                    CREATE_NO_WINDOW
                        | CREATE_NEW_PROCESS_GROUP
                        | CREATE_SUSPENDED
                        | EXTENDED_STARTUPINFO_PRESENT
                        | CREATE_UNICODE_ENVIRONMENT,
                    environment.as_ptr().cast(),
                    folder.as_ptr(),
                    &startup.StartupInfo,
                    &mut info,
                );
                if ok == 0 { Err(last_error()) } else { Ok(()) }
            } else {
                Err(last_error())
            };
            DeleteProcThreadAttributeList(list);
            result
        };
        // The child has its copies now (or nothing was created): close
        // ours, in Explorer or here, so EOF reaches the readers.
        drop(ends);
        created?;

        let process = Owned(info.hProcess);
        let thread = Owned(info.hThread);
        let abort = |why: String| {
            unsafe { TerminateProcess(process.0, 1) };
            Err(why)
        };
        // Defence in depth: a child meant to shed rights must not have them.
        if parent.is_some() {
            let ordinary = token_of(process.0)
                .and_then(|token| elevated(&token))
                .is_some_and(|elevated| !elevated);
            if !ordinary {
                return abort("the program would have started as administrator".to_owned());
            }
        }
        // Into the job while still suspended: everything it starts is in
        // the job too.
        if unsafe { AssignProcessToJobObject(job.0.0, process.0) } == 0 {
            return abort(last_error());
        }
        if unsafe { ResumeThread(thread.0) } == u32::MAX {
            return abort(last_error());
        }
        drop(thread);
        let files = [stdin_write, stdout_read, stderr_read].map(|end| {
            let handle = end.0;
            std::mem::forget(end);
            // SAFETY: the handle is open and owned by nobody else now.
            std::fs::File::from(unsafe { OwnedHandle::from_raw_handle(handle) })
        });
        Ok((
            PipedChild {
                pid: info.dwProcessId,
                process,
                job,
            },
            files,
        ))
    }

    fn last_error() -> String {
        std::io::Error::last_os_error().to_string()
    }

    fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
        text.encode_wide().chain([0]).collect()
    }

    pub fn spawn(exe: &Path, args: &[&str], from_explorer: bool) -> Result<Child, String> {
        let program = wide(exe.as_os_str());
        let mut line = std::ffi::OsString::from("\"");
        line.push(exe);
        line.push("\"");
        for arg in args {
            let quote = if arg.contains(' ') { "\"" } else { "" };
            line.push(" ");
            line.push(quote);
            line.push(arg);
            line.push(quote);
        }
        let mut line = wide(&line);
        let folder = wide(exe.parent().unwrap_or(exe).as_os_str());
        let flags = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;

        if !from_explorer {
            let startup = STARTUPINFOW {
                cb: size_of::<STARTUPINFOW>() as u32,
                ..Default::default()
            };
            return create(&program, &mut line, flags, null(), &folder, &startup);
        }

        let parent = explorer()?;
        check_parent(&parent)?;
        let parent_token = token_of(parent.0).ok_or_else(last_error)?;
        unsafe {
            let mut environment = null_mut();
            if CreateEnvironmentBlock(&mut environment, parent_token.0, 0) == 0 {
                return Err(last_error());
            }
            let mut size = 0;
            InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut size);
            let mut buffer = vec![0u64; size.div_ceil(8)];
            let list = buffer.as_mut_ptr().cast();
            let ready = InitializeProcThreadAttributeList(list, 1, 0, &mut size) != 0;
            let result = if ready
                && UpdateProcThreadAttribute(
                    list,
                    0,
                    PROC_THREAD_ATTRIBUTE_PARENT_PROCESS as usize,
                    (&raw const parent.0).cast(),
                    size_of::<HANDLE>(),
                    null_mut(),
                    null(),
                ) != 0
            {
                let mut startup = STARTUPINFOEXW::default();
                startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
                startup.lpAttributeList = list;
                create(
                    &program,
                    &mut line,
                    flags | EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                    environment,
                    &folder,
                    &startup.StartupInfo,
                )
            } else {
                Err(last_error())
            };
            if ready {
                DeleteProcThreadAttributeList(list);
            }
            DestroyEnvironmentBlock(environment);
            result
        }
    }

    /// `startup` may be the first field of a STARTUPINFOEXW.
    fn create(
        program: &[u16],
        line: &mut [u16],
        flags: u32,
        environment: *const core::ffi::c_void,
        folder: &[u16],
        startup: *const STARTUPINFOW,
    ) -> Result<Child, String> {
        let mut info = PROCESS_INFORMATION::default();
        let ok = unsafe {
            CreateProcessW(
                program.as_ptr(),
                line.as_mut_ptr(),
                null(),
                null(),
                0,
                flags,
                environment,
                folder.as_ptr(),
                startup,
                &mut info,
            )
        };
        if ok == 0 {
            return Err(last_error());
        }
        drop(Owned::new(info.hThread));
        Owned::new(info.hProcess).map(Child).ok_or_else(last_error)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn cmd() -> std::path::PathBuf {
            std::path::PathBuf::from(std::env::var("SystemRoot").unwrap()).join(r"System32\cmd.exe")
        }

        #[test]
        fn runs_a_program_and_reports_its_exit_code() {
            let child = spawn(&cmd(), &["/c", "exit", "7"], false).unwrap();
            assert_eq!(child.wait(20_000), Some(7));
        }

        #[test]
        fn explorer_can_be_the_parent() {
            // Needs a desktop, and an Explorer with ordinary rights.
            let ordinary = explorer()
                .ok()
                .and_then(|process| token_of(process.0))
                .and_then(|token| elevated(&token))
                == Some(false);
            if !ordinary {
                eprintln!("skipped: no Explorer with ordinary rights here");
                return;
            }
            let child = spawn(&cmd(), &["/c", "exit", "7"], true).unwrap();
            assert_eq!(child.wait(20_000), Some(7));
        }

        // -------------------------------------------------------- piped

        use std::io::{Read, Write};

        use crate::user_process::{PipedCommand, spawn_piped};

        fn system32(exe: &str) -> std::path::PathBuf {
            std::path::PathBuf::from(std::env::var("SystemRoot").unwrap())
                .join("System32")
                .join(exe)
        }

        fn powershell() -> std::path::PathBuf {
            system32(r"WindowsPowerShell\v1.0\powershell.exe")
        }

        fn own_env() -> Vec<(OsString, OsString)> {
            std::env::vars_os().collect()
        }

        fn read_all(file: Option<std::fs::File>) -> String {
            let mut text = String::new();
            file.unwrap().read_to_string(&mut text).unwrap();
            text
        }

        /// Runs a PowerShell script that echoes stdin to stdout, writes to
        /// stderr and exits 5.
        fn echo_round_trip(from_explorer: bool) {
            let args: Vec<OsString> = [
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "$i = [Console]::In.ReadToEnd(); [Console]::Out.Write('out:' + $i); \
                 [Console]::Error.Write('err'); exit 5",
            ]
            .map(OsString::from)
            .to_vec();
            let env = own_env();
            let cwd = std::env::temp_dir();
            let mut child = spawn_piped(&PipedCommand {
                program: &powershell(),
                args: &args,
                cwd: &cwd,
                env: &env,
                from_explorer,
            })
            .unwrap();
            // It waits on stdin: look at its rights meanwhile.
            assert!(!super::unexpectedly_elevated(child.pid()) || !from_explorer);
            let mut stdin = child.take_stdin().unwrap();
            stdin.write_all(b"hello {\"a\": 1}").unwrap();
            drop(stdin);
            let out = read_all(child.take_stdout());
            let err = read_all(child.take_stderr());
            assert_eq!(out, "out:hello {\"a\": 1}");
            assert_eq!(err, "err");
            assert_eq!(child.wait(30_000), Some(5));
        }

        #[test]
        fn piped_child_reads_stdin_and_writes_both_streams() {
            echo_round_trip(false);
        }

        #[test]
        fn piped_child_of_explorer_gets_its_pipes() {
            // Needs a desktop, and an Explorer with ordinary rights of the
            // same user (not the case on CI, which runs elevated without a
            // shell window).
            if let Err(why) = check_explorer_parent() {
                eprintln!("skipped: {why}");
                return;
            }
            echo_round_trip(true);
        }

        #[test]
        fn piped_child_gets_exactly_the_given_environment() {
            let env: Vec<(OsString, OsString)> = vec![
                ("SystemRoot".into(), std::env::var_os("SystemRoot").unwrap()),
                ("ZZ_GIVEN".into(), "yes it is".into()),
            ];
            let args: Vec<OsString> = ["/d", "/c", "set"].map(OsString::from).to_vec();
            let cwd = std::env::temp_dir();
            let mut child = spawn_piped(&PipedCommand {
                program: &cmd(),
                args: &args,
                cwd: &cwd,
                env: &env,
                from_explorer: false,
            })
            .unwrap();
            drop(child.take_stdin());
            let out = read_all(child.take_stdout());
            assert!(out.contains("ZZ_GIVEN=yes it is"), "{out}");
            assert!(!out.to_ascii_uppercase().contains("USERPROFILE="), "{out}");
            assert_eq!(child.wait(20_000), Some(0));
        }

        #[test]
        fn kill_tree_ends_the_child() {
            let args: Vec<OsString> = ["-n", "60", "127.0.0.1"].map(OsString::from).to_vec();
            let env = own_env();
            let cwd = std::env::temp_dir();
            let child = spawn_piped(&PipedCommand {
                program: &system32("PING.EXE"),
                args: &args,
                cwd: &cwd,
                env: &env,
                from_explorer: false,
            })
            .unwrap();
            assert_eq!(child.wait(200), None);
            let started = std::time::Instant::now();
            child.kill_tree();
            assert_eq!(child.wait(10_000), Some(1));
            assert!(started.elapsed() < std::time::Duration::from_secs(10));
        }

        #[test]
        fn quoting_round_trips_through_command_line_to_argv() {
            use windows_sys::Win32::Foundation::LocalFree;
            use windows_sys::Win32::UI::Shell::CommandLineToArgvW;
            let args = [
                "plain",
                "two words",
                "",
                "\"",
                "a\\",
                "a b\\",
                "a\\\\\"b",
                "{\"mcpServers\":{\"utility\":{\"url\":\"http://127.0.0.1:1/mcp\"}}}",
                "tab\there",
                "C:\\a b\\",
                "trailing \\\\",
            ];
            let mut line: Vec<u16> = "prog.exe".encode_utf16().collect();
            for arg in args {
                line.push(b' ' as u16);
                crate::user_process::append_quoted(
                    &mut line,
                    &arg.encode_utf16().collect::<Vec<_>>(),
                );
            }
            line.push(0);
            let mut count = 0;
            let argv = unsafe { CommandLineToArgvW(line.as_ptr(), &mut count) };
            assert!(!argv.is_null());
            let parsed: Vec<String> = (0..count as usize)
                .map(|i| unsafe {
                    let p = *argv.add(i);
                    let len = (0..).take_while(|&n| *p.add(n) != 0).count();
                    String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
                })
                .collect();
            unsafe { LocalFree(argv.cast()) };
            assert_eq!(&parsed[1..], &args);
        }

        /// The real de-elevation, run on purpose from an elevated prompt by
        /// `scripts/test-runner-deelevated.ps1`.
        #[test]
        #[ignore = "needs an elevated prompt on a desktop; run by scripts/test-runner-deelevated.ps1"]
        fn deelevated_piped_child_has_ordinary_rights() {
            assert!(
                sheds_rights(),
                "run this test from an elevated prompt (UAC on)"
            );
            check_explorer_parent().unwrap();
            let args: Vec<OsString> = ["/groups", "/fo", "csv"].map(OsString::from).to_vec();
            let env = own_env();
            let cwd = std::env::temp_dir();
            let mut child = spawn_piped(&PipedCommand {
                program: &system32("whoami.exe"),
                args: &args,
                cwd: &cwd,
                env: &env,
                from_explorer: true,
            })
            .unwrap();
            drop(child.take_stdin());
            let out = read_all(child.take_stdout());
            assert_eq!(child.wait(20_000), Some(0));
            // Medium integrity, not high.
            assert!(out.contains("S-1-16-8192"), "{out}");
            assert!(!out.contains("S-1-16-12288"), "{out}");
            println!("de-elevated child: medium integrity, pipes work");
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::path::Path;

    #[derive(Debug)]
    pub struct Child;

    impl Child {
        pub fn wait(&self, _timeout_ms: u32) -> Option<u32> {
            None
        }
    }

    pub fn sheds_rights() -> bool {
        false
    }

    pub fn unexpectedly_elevated(_pid: u32) -> bool {
        false
    }

    pub fn spawn(_exe: &Path, _args: &[&str], _from_explorer: bool) -> Result<Child, String> {
        Err("only supported on Windows".to_owned())
    }

    pub fn check_explorer_parent() -> Result<(), String> {
        Err("only supported on Windows".to_owned())
    }

    #[derive(Debug)]
    pub struct PipedChild;

    impl PipedChild {
        pub fn pid(&self) -> u32 {
            0
        }

        pub fn wait(&self, _timeout_ms: u32) -> Option<u32> {
            None
        }

        pub fn kill_tree(&self) {}
    }

    pub fn spawn_piped(
        _command: &super::PipedCommand<'_>,
    ) -> Result<(PipedChild, [std::fs::File; 3]), String> {
        Err("only supported on Windows".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_relative_programs_and_arguments_that_break_quoting() {
        assert!(spawn(Path::new("cmd.exe"), &[]).is_err());
        let absolute = std::env::current_exe().unwrap();
        assert!(spawn(&absolute, &[r"C:\a b\"]).is_err());
        assert!(spawn(&absolute, &["\"x\""]).is_err());
    }

    #[test]
    fn piped_commands_are_validated_first() {
        let exe = std::env::current_exe().unwrap();
        let cwd = std::env::temp_dir();
        let command = |program: &Path, args: &[OsString], env: &[(OsString, OsString)]| {
            spawn_piped(&PipedCommand {
                program,
                args,
                cwd: &cwd,
                env,
                from_explorer: false,
            })
            .map(|_| ())
        };
        let err = command(Path::new("claude.exe"), &[], &[]).unwrap_err();
        assert!(err.contains("absolute"), "{err}");
        for batch in [r"C:\tools\opencode.cmd", r"C:\tools\run.BAT"] {
            let err = command(Path::new(batch), &[], &[]).unwrap_err();
            assert!(err.contains("batch file"), "{err}");
        }
        let err = command(&exe, &["a\0b".into()], &[]).unwrap_err();
        assert!(err.contains("NUL"), "{err}");
        for name in ["", "A=B", "X\0"] {
            let err = command(&exe, &[], &[(name.into(), "v".into())]).unwrap_err();
            assert!(err.contains("not valid"), "{err}");
        }
    }

    #[test]
    fn this_test_is_not_unexpectedly_elevated_unless_run_so() {
        assert_eq!(
            unexpectedly_elevated(std::process::id()),
            imp::sheds_rights()
        );
    }
}
