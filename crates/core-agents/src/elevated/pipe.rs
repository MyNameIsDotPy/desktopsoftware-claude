// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Windows: the named pipe, the `runas` launch, the process checks, the
//! app's [`PipeElevatedRunner`] and the helper's [`run_helper`].
//!
//! The pipe (`\\.\pipe\utility-agent-<32 random hex>`):
//!
//! - is created with `FILE_FLAG_FIRST_PIPE_INSTANCE` and one instance at
//!   most, so nobody can have made it first or add a second instance;
//! - rejects remote clients (`PIPE_REJECT_REMOTE_CLIENTS`);
//! - has a protected DACL with a single entry: the current user's SID. The
//!   elevated helper runs as the same user (UAC's linked, elevated token
//!   has the same user SID, with Administrators enabled), so that one entry
//!   lets it in; SYSTEM and Administrators are not listed and not needed;
//! - is opened by the helper with `SECURITY_IDENTIFICATION`, so the server
//!   can never impersonate the helper's elevated token.
//!
//! Both ends use overlapped I/O so every wait has a timeout.

use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_BROKEN_PIPE, ERROR_CANCELLED, ERROR_IO_PENDING, ERROR_NO_DATA,
    ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, GENERIC_READ, GENERIC_WRITE, GetLastError,
    HANDLE, HWND, INVALID_HANDLE_VALUE, LocalFree, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_ELEVATION, TOKEN_QUERY,
    TOKEN_USER, TokenElevation, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, GetNamedPipeServerProcessId,
    PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentProcessId, GetExitCodeProcess, GetProcessId,
    OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW, WaitForMultipleObjects, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

use super::allowlist::{admin_steps, check_request};
use super::helper::{HelperConfig, HelperExit, serve};
use super::session::PipeSession;
use super::settings::load_policy;
use super::verify::{NONCE_LEN, ProcessInfo, nonce_hash, to_hex, verify_client, verify_server};
use super::{CONNECT_TIMEOUT, IDLE_TIMEOUT, PIPE_PREFIX, STEP_TIMEOUT, SWITCH};
use crate::engine::system_clock;
use crate::error::ToolError;
use crate::exec::{ElevatedRunner, ElevatedSession};
use crate::plan::Plan;
use crate::registry::ToolRegistry;

/// Size of each pipe buffer.
const BUFFER: u32 = 64 * 1024;

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

fn last_error() -> io::Error {
    io::Error::last_os_error()
}

fn millis(d: Duration) -> u32 {
    u32::try_from(d.as_millis()).unwrap_or(u32::MAX - 1)
}

/// A handle closed on drop.
#[derive(Debug)]
struct Owned(HANDLE);

impl Owned {
    fn new(handle: HANDLE) -> io::Result<Self> {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            Err(last_error())
        } else {
            Ok(Self(handle))
        }
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: a handle this value owns, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

// SAFETY: kernel handles may be used from any thread.
unsafe impl Send for Owned {}
// SAFETY: as above; the methods taking `&self` only query the handle.
unsafe impl Sync for Owned {}

/// Random bytes from the operating system.
fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).map_err(|err| io::Error::other(err.to_string()))?;
    Ok(bytes)
}

/// A fresh pipe name: [`PIPE_PREFIX`] and 32 random hex digits.
pub fn new_pipe_name() -> io::Result<String> {
    Ok(format!("{PIPE_PREFIX}{}", to_hex(&random::<16>()?)))
}

/// Whether `name` is a pipe name [`new_pipe_name`] could have made.
pub fn is_pipe_name(name: &str) -> bool {
    name.strip_prefix(PIPE_PREFIX).is_some_and(|suffix| {
        suffix.len() == 32
            && suffix
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
    })
}

/// One end of the pipe.
pub struct Pipe {
    handle: Owned,
    event: Owned,
    timeout_ms: u32,
}

impl std::fmt::Debug for Pipe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pipe")
            .field("timeout_ms", &self.timeout_ms)
            .finish_non_exhaustive()
    }
}

impl Pipe {
    fn new(handle: HANDLE) -> io::Result<Self> {
        let handle = Owned::new(handle)?;
        // SAFETY: plain call; a manual-reset event, initially unset.
        let event = Owned::new(unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) })?;
        Ok(Self {
            handle,
            event,
            timeout_ms: millis(IDLE_TIMEOUT),
        })
    }

    /// How long each read or write may take before it fails with
    /// [`io::ErrorKind::TimedOut`].
    pub fn set_timeout(&mut self, timeout: Duration) {
        self.timeout_ms = millis(timeout);
    }

    fn overlapped(&self) -> OVERLAPPED {
        // SAFETY: OVERLAPPED is plain data; all zero is its initial state.
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.hEvent = self.event.0;
        ov
    }

    /// Finishes an overlapped operation that `started` (its return value)
    /// began with `ov`, waiting at most the timeout.
    fn finish(&self, started: i32, ov: &OVERLAPPED) -> io::Result<u32> {
        // SAFETY: `ov` is the live OVERLAPPED of an operation on this
        // handle; it outlives the operation, which is complete or cancelled
        // (and waited for) before this returns.
        unsafe {
            if started == 0 {
                let err = GetLastError();
                if err != ERROR_IO_PENDING {
                    return Err(io::Error::from_raw_os_error(err as i32));
                }
                if WaitForSingleObject(self.event.0, self.timeout_ms) != WAIT_OBJECT_0 {
                    CancelIoEx(self.handle.0, ov);
                    let mut n = 0;
                    GetOverlappedResult(self.handle.0, ov, &mut n, 1);
                    return Err(io::ErrorKind::TimedOut.into());
                }
            }
            let mut n = 0;
            if GetOverlappedResult(self.handle.0, ov, &mut n, 0) == 0 {
                return Err(last_error());
            }
            Ok(n)
        }
    }

    /// The process id of the pipe's client (app side).
    pub fn client_pid(&self) -> io::Result<u32> {
        let mut pid = 0;
        // SAFETY: a pipe handle and a valid out pointer.
        if unsafe { GetNamedPipeClientProcessId(self.handle.0, &mut pid) } == 0 {
            return Err(last_error());
        }
        Ok(pid)
    }

    /// The process id of the pipe's server (helper side).
    pub fn server_pid(&self) -> io::Result<u32> {
        let mut pid = 0;
        // SAFETY: a pipe handle and a valid out pointer.
        if unsafe { GetNamedPipeServerProcessId(self.handle.0, &mut pid) } == 0 {
            return Err(last_error());
        }
        Ok(pid)
    }
}

impl Read for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
        let ov = self.overlapped();
        // SAFETY: `buf` is valid for `len` bytes until `finish` returns.
        let started = unsafe {
            ReadFile(
                self.handle.0,
                buf.as_mut_ptr(),
                len,
                std::ptr::null_mut(),
                (&raw const ov).cast_mut(),
            )
        };
        match self.finish(started, &ov) {
            Ok(n) => Ok(n as usize),
            // The other end closed: end of stream.
            Err(err)
                if [ERROR_BROKEN_PIPE, ERROR_PIPE_NOT_CONNECTED, ERROR_NO_DATA]
                    .iter()
                    .any(|&code| err.raw_os_error() == Some(code as i32)) =>
            {
                Ok(0)
            }
            Err(err) => Err(err),
        }
    }
}

impl Write for Pipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
        let ov = self.overlapped();
        // SAFETY: `buf` is valid for `len` bytes until `finish` returns.
        let started = unsafe {
            WriteFile(
                self.handle.0,
                buf.as_ptr(),
                len,
                std::ptr::null_mut(),
                (&raw const ov).cast_mut(),
            )
        };
        self.finish(started, &ov).map(|n| n as usize)
    }

    fn flush(&mut self) -> io::Result<()> {
        // Written bytes are in the pipe once `write` returns.
        Ok(())
    }
}

/// The current user's SID, as `S-1-5-21-...`.
pub fn current_user_sid() -> io::Result<String> {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: the pseudo handle of this process and a valid out pointer.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(last_error());
    }
    let token = Owned::new(token)?;
    Ok(token_info(&token)?.1)
}

/// Whether the token is elevated, and its user's SID.
fn token_info(token: &Owned) -> io::Result<(bool, String)> {
    // SAFETY: valid buffers of the sizes passed; the SID points into
    // `buf`, which lives until it is converted; the string is freed.
    unsafe {
        let mut elevation = TOKEN_ELEVATION::default();
        let mut returned = 0u32;
        if GetTokenInformation(
            token.0,
            TokenElevation,
            (&raw mut elevation).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        ) == 0
        {
            return Err(last_error());
        }
        // TOKEN_USER plus its SID; 256 bytes is more than any SID needs.
        let mut buf = vec![0u64; 32];
        if GetTokenInformation(
            token.0,
            TokenUser,
            buf.as_mut_ptr().cast(),
            (buf.len() * 8) as u32,
            &mut returned,
        ) == 0
        {
            return Err(last_error());
        }
        let user = &*(buf.as_ptr().cast::<TOKEN_USER>());
        let mut text: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut text) == 0 {
            return Err(last_error());
        }
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        Ok((elevation.TokenIsElevated != 0, sid))
    }
}

/// The full Win32 path of the exe of an open process.
fn image_of(process: HANDLE) -> io::Result<PathBuf> {
    let mut buf = vec![0u16; 32_768];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` holds `len` u16s.
    if unsafe {
        QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len)
    } == 0
    {
        return Err(last_error());
    }
    Ok(PathBuf::from(OsString::from_wide(&buf[..len as usize])))
}

/// Image path, elevation and user of process `pid`. Needs only
/// `PROCESS_QUERY_LIMITED_INFORMATION` and `TOKEN_QUERY`, which a
/// process of the same user may have on an elevated process too.
pub fn process_info(pid: u32) -> io::Result<ProcessInfo> {
    // SAFETY: plain call.
    let process = Owned::new(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) })?;
    let image = image_of(process.0)?;
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: an open process handle and a valid out pointer.
    if unsafe { OpenProcessToken(process.0, TOKEN_QUERY, &mut token) } == 0 {
        return Err(last_error());
    }
    let token = Owned::new(token)?;
    let (elevated, user_sid) = token_info(&token)?;
    Ok(ProcessInfo {
        pid,
        image,
        elevated,
        user_sid,
    })
}

/// [`process_info`] of this process.
pub fn own_info() -> io::Result<ProcessInfo> {
    // SAFETY: plain call.
    process_info(unsafe { GetCurrentProcessId() })
}

/// This process's parent process id.
pub fn parent_pid() -> io::Result<u32> {
    // SAFETY: plain calls; the entry is plain data with its size set.
    unsafe {
        let me = GetCurrentProcessId();
        let snapshot = Owned::new(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0))?;
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snapshot.0, &mut entry);
        while ok != 0 {
            if entry.th32ProcessID == me {
                return Ok(entry.th32ParentProcessID);
            }
            ok = Process32NextW(snapshot.0, &mut entry);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "this process is not in the process list",
    ))
}

/// Creates the server end of pipe `name`: first instance, one instance,
/// local clients only, DACL for the current user only.
pub fn create_server(name: &str) -> io::Result<Pipe> {
    let sddl = format!("D:P(A;;GA;;;{})", current_user_sid()?);
    let sddl = wide(OsStr::new(&sddl));
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: a zero-terminated string and a valid out pointer; the
    // descriptor is freed below, after the pipe was created with it.
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(last_error());
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let name = wide(OsStr::new(name));
        let handle = CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            BUFFER,
            BUFFER,
            0,
            &attributes,
        );
        let error = last_error();
        LocalFree(descriptor);
        if handle == INVALID_HANDLE_VALUE {
            return Err(error);
        }
        Pipe::new(handle)
    }
}

/// Opens the client end of pipe `name` (helper side), identification
/// level only.
pub fn connect(name: &str) -> io::Result<Pipe> {
    let name = wide(OsStr::new(name));
    // SAFETY: a zero-terminated name; no security attributes or template.
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(last_error());
    }
    Pipe::new(handle)
}

/// A process the app started, closed on drop.
#[derive(Debug)]
pub struct Process(Owned);

impl Process {
    /// Its exit code, if it has exited.
    pub fn exit_code(&self) -> Option<u32> {
        let mut code = 0;
        // SAFETY: an open process handle and a valid out pointer.
        let ok = unsafe { GetExitCodeProcess(self.0.0, &mut code) } != 0;
        // 259 is STILL_ACTIVE.
        (ok && code != 259).then_some(code)
    }
}

/// Why no helper connected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectError {
    /// Nothing connected in time.
    Timeout,
    /// The helper exited first, with this code.
    HelperExited(Option<u32>),
    /// The pipe failed.
    Io(String),
}

/// Waits until a client connects to `pipe`, at most `timeout`, and stops
/// early if `helper` exits.
pub fn wait_for_client(
    pipe: &Pipe,
    timeout: Duration,
    helper: Option<&Process>,
) -> Result<(), ConnectError> {
    let ov = pipe.overlapped();
    // SAFETY: `ov` lives until the operation is complete or cancelled and
    // waited for, below.
    unsafe {
        if ConnectNamedPipe(pipe.handle.0, (&raw const ov).cast_mut()) == 0 {
            match GetLastError() {
                ERROR_PIPE_CONNECTED => return Ok(()),
                ERROR_IO_PENDING => {}
                code => {
                    return Err(ConnectError::Io(
                        io::Error::from_raw_os_error(code as i32).to_string(),
                    ));
                }
            }
        }
        let mut handles = vec![pipe.event.0];
        if let Some(process) = helper {
            handles.push(process.0.0);
        }
        let waited =
            WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, millis(timeout));
        if waited == WAIT_OBJECT_0 {
            let mut n = 0;
            if GetOverlappedResult(pipe.handle.0, &ov, &mut n, 0) == 0 {
                return Err(ConnectError::Io(last_error().to_string()));
            }
            return Ok(());
        }
        CancelIoEx(pipe.handle.0, &ov);
        let mut n = 0;
        GetOverlappedResult(pipe.handle.0, &ov, &mut n, 1);
        if waited == WAIT_TIMEOUT {
            Err(ConnectError::Timeout)
        } else if waited == WAIT_OBJECT_0 + 1 {
            Err(ConnectError::HelperExited(
                helper.and_then(Process::exit_code),
            ))
        } else {
            Err(ConnectError::Io(last_error().to_string()))
        }
    }
}

/// The message when the user said No to the administrator prompt.
pub const UAC_REFUSED: &str =
    "Windows didn't get your permission, so the steps that need administrator rights didn't run.";

/// Starts `exe` with `args` through `runas` (the UAC prompt), hidden. The
/// prompt is owned by window `owner` (a raw `HWND`) when given, so it comes
/// up in front of the app instead of behind it.
pub fn launch_runas(exe: &Path, args: &str, owner: Option<isize>) -> Result<Process, ToolError> {
    let verb = wide(OsStr::new("runas"));
    let file = wide(exe.as_os_str());
    let params = wide(OsStr::new(args));
    // SAFETY: SHELLEXECUTEINFOW is plain data; all strings are
    // zero-terminated and outlive the call.
    unsafe {
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = params.as_ptr();
        info.nShow = SW_HIDE;
        info.hwnd = owner.map_or(std::ptr::null_mut(), |hwnd| hwnd as HWND);
        if ShellExecuteExW(&mut info) == 0 {
            let code = GetLastError();
            return Err(ToolError::Failed(if code == ERROR_CANCELLED {
                UAC_REFUSED.to_owned()
            } else {
                format!(
                    "The elevated helper couldn't be started: {}",
                    io::Error::from_raw_os_error(code as i32)
                )
            }));
        }
        Owned::new(info.hProcess).map(Process).map_err(|_| {
            ToolError::Failed(
                "Windows started the elevated helper but gave no handle to it.".into(),
            )
        })
    }
}

/// A started helper.
#[derive(Debug)]
pub struct Launched {
    /// Its process id: the only process allowed to connect.
    pub pid: u32,
    /// Its handle, to notice when it exits early (`None` in tests).
    pub process: Option<Process>,
}

/// Starts the helper for a pipe (a seam, so tests start it in-process).
pub trait HelperLauncher: Send + Sync {
    /// Starts the helper with `<pipe> <nonce-hash>`.
    fn launch(&self, pipe: &str, nonce_hash: &str) -> Result<Launched, ToolError>;
}

/// Gives the window (a raw `HWND`) that owns the UAC prompt, asked each
/// time a helper starts (the window may be re-created or hidden).
pub type OwnerWindow = Arc<dyn Fn() -> Option<isize> + Send + Sync>;

/// The real launcher: this exe, `--agent-elevated <pipe> <nonce-hash>`,
/// through `runas`, the prompt owned by `owner`'s window if it gives one.
#[derive(Default, Clone)]
pub struct RunasLauncher {
    /// The window that owns the prompt.
    pub owner: Option<OwnerWindow>,
}

impl std::fmt::Debug for RunasLauncher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunasLauncher")
            .field("owner", &self.owner.is_some())
            .finish()
    }
}

impl HelperLauncher for RunasLauncher {
    fn launch(&self, pipe: &str, nonce_hash: &str) -> Result<Launched, ToolError> {
        let me = own_info().map_err(|err| {
            ToolError::Failed(format!(
                "The app could not find its own program file: {err}."
            ))
        })?;
        let owner = self.owner.as_ref().and_then(|window| window());
        let process = launch_runas(&me.image, &format!("{SWITCH} {pipe} {nonce_hash}"), owner)?;
        // SAFETY: an open process handle.
        let pid = unsafe { GetProcessId(process.0.0) };
        if pid == 0 {
            return Err(ToolError::Failed(
                "Windows started the elevated helper but did not say which process it is.".into(),
            ));
        }
        Ok(Launched {
            pid,
            process: Some(process),
        })
    }
}

/// The app's check of the client that connected (a seam, so tests can
/// stand in for "elevated").
pub trait ClientCheck: Send + Sync {
    /// Ok if the client of `pipe` is the helper started as `launched`.
    fn check(&self, pipe: &Pipe, launched: u32) -> Result<(), String>;
}

/// The real check: [`verify_client`] on the client's process.
#[derive(Debug, Default, Clone, Copy)]
pub struct ProcessClientCheck;

impl ClientCheck for ProcessClientCheck {
    fn check(&self, pipe: &Pipe, launched: u32) -> Result<(), String> {
        let pid = pipe
            .client_pid()
            .map_err(|err| format!("the program that connected could not be identified ({err})"))?;
        let client = process_info(pid)
            .map_err(|err| format!("the program that connected could not be checked ({err})"))?;
        let me = own_info().map_err(|err| format!("the app could not check itself ({err})"))?;
        verify_client(launched, &me, &client)
    }
}

/// The [`ElevatedRunner`] of the app: one helper per plan over a pipe.
pub struct PipeElevatedRunner {
    registry: Arc<ToolRegistry>,
    launcher: Box<dyn HelperLauncher>,
    check: Box<dyn ClientCheck>,
    connect_timeout: Duration,
    step_timeout: Duration,
}

impl std::fmt::Debug for PipeElevatedRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PipeElevatedRunner")
            .field("connect_timeout", &self.connect_timeout)
            .finish_non_exhaustive()
    }
}

impl PipeElevatedRunner {
    /// The real runner: `runas` (prompt without an owner window), process
    /// checks, [`CONNECT_TIMEOUT`].
    pub fn new(registry: Arc<ToolRegistry>) -> Self {
        Self::with_owner(registry, None)
    }

    /// The real runner with the UAC prompt owned by `owner`'s window (the
    /// app's main window), asked when each helper starts.
    pub fn with_owner(registry: Arc<ToolRegistry>, owner: Option<OwnerWindow>) -> Self {
        Self::with_parts(
            registry,
            Box::new(RunasLauncher { owner }),
            Box::new(ProcessClientCheck),
            CONNECT_TIMEOUT,
        )
    }

    /// A runner with other launch and check parts (tests).
    pub fn with_parts(
        registry: Arc<ToolRegistry>,
        launcher: Box<dyn HelperLauncher>,
        check: Box<dyn ClientCheck>,
        connect_timeout: Duration,
    ) -> Self {
        Self {
            registry,
            launcher,
            check,
            connect_timeout,
            step_timeout: STEP_TIMEOUT,
        }
    }
}

fn failed(message: impl Into<String>) -> ToolError {
    ToolError::Failed(message.into())
}

impl ElevatedRunner for PipeElevatedRunner {
    fn open(&self, plan: &Plan) -> Result<Box<dyn ElevatedSession>, ToolError> {
        // Refuse here what the helper would refuse: no prompt for nothing.
        let steps = admin_steps(&self.registry, plan);
        check_request(&self.registry, plan, &steps).map_err(failed)?;

        let name = new_pipe_name()
            .map_err(|err| failed(format!("No random name for the pipe: {err}.")))?;
        let mut pipe = create_server(&name).map_err(|err| {
            failed(format!(
                "The connection to the elevated helper could not be made: {err}."
            ))
        })?;
        let nonce = random::<NONCE_LEN>()
            .map_err(|err| failed(format!("No random nonce for the helper: {err}.")))?;
        let launched = self.launcher.launch(&name, &nonce_hash(&nonce))?;

        match wait_for_client(&pipe, self.connect_timeout, launched.process.as_ref()) {
            Ok(()) => {}
            Err(ConnectError::Timeout) => {
                return Err(failed(format!(
                    "The elevated helper didn't connect within {} seconds. The plan is still approved; try again.",
                    self.connect_timeout.as_secs()
                )));
            }
            Err(ConnectError::HelperExited(code)) => {
                let code = code.map_or_else(|| "unknown".to_owned(), |c| c.to_string());
                return Err(failed(format!(
                    "The elevated helper stopped before it connected (exit code {code})."
                )));
            }
            Err(ConnectError::Io(why)) => {
                return Err(failed(format!(
                    "The elevated helper could not connect: {why}."
                )));
            }
        }
        self.check.check(&pipe, launched.pid).map_err(|why| {
            failed(format!(
                "Nothing was sent to the elevated helper because {why}"
            ))
        })?;
        pipe.set_timeout(self.step_timeout);
        let session = PipeSession::start(pipe, &nonce, plan, &steps)?;
        Ok(Box::new(session))
    }
}

/// What [`run_helper`] needs from the app.
pub struct HelperSetup {
    /// The tools and step handlers, built as the app builds them.
    pub registry: Arc<ToolRegistry>,
    /// The app's saved settings file (read-only).
    pub settings_path: PathBuf,
    /// Extra always-denied paths (the app's data folder).
    pub extra_denied: Vec<PathBuf>,
}

impl std::fmt::Debug for HelperSetup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HelperSetup")
            .field("settings_path", &self.settings_path)
            .finish_non_exhaustive()
    }
}

/// The helper process: `args` are the arguments after [`SWITCH`]. Checks
/// it is elevated, connects, checks the pipe's server is its parent and
/// runs this exe, then serves one session. Returns the exit code.
pub fn run_helper(args: &[String], setup: HelperSetup) -> HelperExit {
    let [pipe_name, hash] = args else {
        return HelperExit::BadArguments;
    };
    if !is_pipe_name(pipe_name) || super::verify::from_hex(hash).is_none_or(|h| h.len() != 32) {
        return HelperExit::BadArguments;
    }
    if !core_system::elevation::is_elevated() {
        return HelperExit::NotElevated;
    }
    let Ok(mut pipe) = connect(pipe_name) else {
        return HelperExit::NoPipe;
    };
    let server_ok = (|| -> Result<(), String> {
        let server = pipe.server_pid().map_err(|e| e.to_string())?;
        let parent = parent_pid().map_err(|e| e.to_string())?;
        let me = own_info().map_err(|e| e.to_string())?;
        let info = process_info(server).map_err(|e| e.to_string())?;
        verify_server(parent, &me, &info)
    })();
    if server_ok.is_err() {
        // Nothing is said to a server that is not the app.
        return HelperExit::WrongServer;
    }
    let config = HelperConfig {
        registry: setup.registry,
        policy: load_policy(&setup.settings_path, setup.extra_denied).map(Arc::new),
        nonce_hash: hash.to_ascii_lowercase(),
        clock: system_clock(),
    };
    pipe.set_timeout(IDLE_TIMEOUT);
    serve(&mut pipe, &config)
}
