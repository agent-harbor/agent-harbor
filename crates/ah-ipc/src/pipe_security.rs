// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows named pipes that only their own user can open, under names of
//! that user, and whose clients check who serves them
//! (`specs/Auto-Daemonization.md` § Windows named pipes).
//!
//! A named pipe created with NULL `SECURITY_ATTRIBUTES` gets the default
//! security descriptor, whose DACL grants Everyone and the anonymous account
//! read access
//! (<https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-createnamedpipew>),
//! and pipe names are one machine-wide namespace. Another local account could
//! therefore read what a server writes to a client that opened it read-only (a
//! recorder follower's backlog and terminal output), or create a well-known
//! name while no server of this user holds it (before the first `ah` after
//! logon, after the daemon's idle exit, during a restart) and have this
//! user's clients talk to it instead. Every pipe this crate serves or
//! connects to is therefore:
//!
//! - **named per user**: a name derived from a path carries the user's SID
//!   ([`user_scoped_pipe_name`], [`endpoint_pipe_name`]), so two accounts'
//!   endpoints never share a name, and a name chosen as a literal
//!   `\\.\pipe\` name is the caller's to scope (the task manager's is);
//! - **created owner-only**: a protected DACL that allows the user's SID and
//!   LocalSystem and nobody else, with the user as the owner
//!   ([`owner_only_pipe_sddl`]), and `PIPE_REJECT_REMOTE_CLIENTS` (no SMB
//!   client); every instance, not only the first;
//! - **its own first instance**: `FILE_FLAG_FIRST_PIPE_INSTANCE`. When it
//!   fails another process holds the name, which may be a squatter, and the
//!   listener refuses to start: it never retries without the flag, takes no
//!   other name and shares no instance ([`create_owner_only_pipe`]);
//! - **checked by its trusted clients**: before anything is sent, the client
//!   asks the pipe for its server's process id (`GetNamedPipeServerProcessId`)
//!   and that process's token for its user, and refuses a server that runs as
//!   anybody else or that it cannot identify ([`verify_pipe_server`],
//!   [`crate::connect_trusted`]).
//!
//! The operating system is reached through [`PipeOs`], so this policy is
//! compiled and tested on every platform against a fake; [`WindowsPipeOs`]
//! is the Windows implementation.

use std::io;
use std::path::Path;

/// The prefix of a local named pipe's name. A remote `\\server\pipe\` name is
/// never produced.
pub const PIPE_PREFIX: &str = r"\\.\pipe\";

/// The longest pipe name Windows accepts: "the entire pipe name string can be
/// up to 256 characters long"
/// (<https://learn.microsoft.com/en-us/windows/win32/ipc/pipe-names>).
pub const MAX_PIPE_NAME_LEN: usize = 256;

/// The SDDL alias of LocalSystem (`S-1-5-18`), the one principal besides the
/// user that an ah-ipc pipe's DACL allows.
const LOCAL_SYSTEM_SDDL_ALIAS: &str = "SY";

/// Whether `sid` is a string SID: `S-1-` and dash-separated decimal numbers
/// (<https://learn.microsoft.com/en-us/windows/win32/secauthz/sid-components>).
pub fn is_string_sid(sid: &str) -> bool {
    sid.strip_prefix("S-1-").is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .split('-')
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
    })
}

fn require_string_sid(sid: &str) -> io::Result<()> {
    if is_string_sid(sid) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{sid:?} is not a string SID"),
        ))
    }
}

/// The security descriptor every ah-ipc pipe instance is created with, in
/// SDDL
/// (<https://learn.microsoft.com/en-us/windows/win32/secauthz/security-descriptor-string-format>):
/// owned by `user_sid`, with a protected DACL (`P`: nothing is inherited)
/// whose two entries allow `user_sid` and LocalSystem (`SY`) all access
/// (`GA`). No other principal, the Administrators group, Everyone and the
/// anonymous account included, is granted anything.
pub fn owner_only_pipe_sddl(user_sid: &str) -> io::Result<String> {
    require_string_sid(user_sid)?;
    Ok(format!(
        "O:{user_sid}D:P(A;;GA;;;{user_sid})(A;;GA;;;{LOCAL_SYSTEM_SDDL_ALIAS})"
    ))
}

/// `raw` with every character outside `[A-Za-z0-9._-]` written `-`: the pipe
/// name text a path contributes (a pipe name cannot hold a backslash).
pub fn sanitize_pipe_component(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// The name of the pipe `component` (pipe name text, without the
/// [`PIPE_PREFIX`]) for the user `user_sid`: `\\.\pipe\<component>.<SID>`.
///
/// When that would exceed [`MAX_PIPE_NAME_LEN`], the component is cut short
/// and a digest of all of it is added (`~<16 hex digits>`), so two long
/// components stay two names and the name never depends on the build that
/// computes it (the digest is FNV-1a, fixed here, not `std`'s hasher, whose
/// algorithm may change between releases).
pub fn user_scoped_pipe_name(component: &str, user_sid: &str) -> io::Result<String> {
    require_string_sid(user_sid)?;
    if component.is_empty() || component.contains('\\') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{component:?} is not a pipe name component"),
        ));
    }
    let name = format!("{PIPE_PREFIX}{component}.{user_sid}");
    if name.chars().count() <= MAX_PIPE_NAME_LEN {
        return Ok(name);
    }
    let suffix = format!("~{:016x}.{user_sid}", fnv1a_64(component.as_bytes()));
    let room = MAX_PIPE_NAME_LEN
        .checked_sub(PIPE_PREFIX.len() + suffix.len())
        .filter(|room| *room > 0)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("the SID {user_sid} leaves no room for a pipe name"),
            )
        })?;
    let kept: String = component.chars().take(room).collect();
    Ok(format!("{PIPE_PREFIX}{kept}{suffix}"))
}

/// FNV-1a, 64 bits (<http://www.isthe.com/chongo/tech/comp/fnv/>).
fn fnv1a_64(bytes: &[u8]) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    bytes.iter().fold(OFFSET_BASIS, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(PRIME)
    })
}

/// What [`create_owner_only_pipe`] asks the operating system for: one server
/// instance of a pipe (`CreateNamedPipeW`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PipeCreateRequest {
    /// The whole name, `\\.\pipe\…`.
    pub name: String,
    /// The security descriptor, in SDDL ([`owner_only_pipe_sddl`]).
    pub sddl: String,
    /// `FILE_FLAG_FIRST_PIPE_INSTANCE`: creating the name, which fails when
    /// any process already holds it.
    pub first_instance: bool,
    /// `PIPE_REJECT_REMOTE_CLIENTS`.
    pub reject_remote_clients: bool,
}

/// The operating-system calls the pipe policy of this module needs.
/// [`WindowsPipeOs`] makes them on Windows; tests use a fake.
pub trait PipeOs {
    /// A server instance [`Self::create_pipe`] created.
    type Server;
    /// A client end [`Self::open_client`] opened.
    type Client;

    /// Create one server instance exactly as `request` says.
    fn create_pipe(&self, request: &PipeCreateRequest) -> io::Result<Self::Server>;

    /// Open the client end of the pipe `name` (for reading and writing).
    fn open_client(&self, name: &str) -> io::Result<Self::Client>;

    /// The id of the process that serves the pipe `client` is connected to
    /// (`GetNamedPipeServerProcessId`).
    fn server_process_id(&self, client: &Self::Client) -> io::Result<u32>;

    /// The user SID of the process `pid`'s primary token, as a string SID.
    fn process_user_sid(&self, pid: u32) -> io::Result<String>;

    /// The user SID of this process's token, as a string SID.
    fn current_user_sid(&self) -> io::Result<String> {
        self.process_user_sid(std::process::id())
    }
}

/// The pipe name ah-ipc serves and connects to for the endpoint `path`, as
/// the user `os` runs as: a literal `\\.\pipe\` name as it is (its scope is
/// the caller's choice), else [`user_scoped_pipe_name`] of the path's text.
pub fn endpoint_pipe_name<O: PipeOs + ?Sized>(os: &O, path: &Path) -> io::Result<String> {
    let raw = path.to_string_lossy();
    if raw.starts_with(PIPE_PREFIX) {
        return Ok(raw.into_owned());
    }
    user_scoped_pipe_name(&sanitize_pipe_component(&raw), &os.current_user_sid()?)
}

/// Create an instance of the pipe `name`, owner-only
/// ([`owner_only_pipe_sddl`], `PIPE_REJECT_REMOTE_CLIENTS`). The first
/// instance of a listener (`first_instance`) creates the name with
/// `FILE_FLAG_FIRST_PIPE_INSTANCE`.
///
/// # Errors
///
/// When the first instance cannot be created the name is held by another
/// process, possibly a squatter that wants this user's clients: the error
/// says so and keeps the operating system's error kind
/// (`ERROR_ACCESS_DENIED` is [`io::ErrorKind::PermissionDenied`]), and
/// nothing else is tried — no instance without the flag, no other name.
pub fn create_owner_only_pipe<O: PipeOs + ?Sized>(
    os: &O,
    name: &str,
    first_instance: bool,
) -> io::Result<O::Server> {
    let user_sid = os.current_user_sid()?;
    let request = PipeCreateRequest {
        name: name.to_string(),
        sddl: owner_only_pipe_sddl(&user_sid)?,
        first_instance,
        reject_remote_clients: true,
    };
    os.create_pipe(&request).map_err(|error| {
        if first_instance {
            name_held_by_another_process(name, &error)
        } else {
            error
        }
    })
}

fn name_held_by_another_process(name: &str, error: &io::Error) -> io::Error {
    io::Error::new(
        error.kind(),
        format!(
            "refusing to serve the named pipe {name}: another process already holds the name \
             (FILE_FLAG_FIRST_PIPE_INSTANCE failed: {error}). It is a server of this user that \
             is still running, or another account squatting on the name so that this user's \
             clients talk to it; no other name and no shared instance is used instead"
        ),
    )
}

/// Check, before anything is sent, that the process serving the pipe `name`
/// that `client` opened runs as the user this process runs as: the server's
/// process id (`GetNamedPipeServerProcessId`), then that process's token
/// user.
///
/// # Errors
///
/// [`io::ErrorKind::PermissionDenied`], with the reason, when the server
/// runs as another user, or when its process or user cannot be read (a
/// server that cannot be identified is not trusted).
pub fn verify_pipe_server<O: PipeOs + ?Sized>(
    os: &O,
    client: &O::Client,
    name: &str,
) -> io::Result<()> {
    let refuse = |reason: String| {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("refusing the server of the named pipe {name}: {reason}"),
        )
    };
    let own_sid = os
        .current_user_sid()
        .map_err(|error| refuse(format!("this process's user cannot be read: {error}")))?;
    let pid = os.server_process_id(client).map_err(|error| {
        refuse(format!(
            "the pipe does not name its server process: {error}"
        ))
    })?;
    let server_sid = os.process_user_sid(pid).map_err(|error| {
        refuse(format!(
            "the user of the server process {pid} cannot be read: {error}"
        ))
    })?;
    if !server_sid.eq_ignore_ascii_case(&own_sid) {
        return Err(refuse(format!(
            "the server process {pid} runs as {server_sid}, not as this user ({own_sid})"
        )));
    }
    Ok(())
}

/// How often and how long a client retries opening a pipe that is missing or
/// busy (`ERROR_PIPE_BUSY` while the server creates its next instance).
const OPEN_ATTEMPTS: usize = 100;
const OPEN_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(50);

/// Open the client end of the endpoint `path` ([`endpoint_pipe_name`]),
/// retrying while it is missing or busy, and, when `verify_server` is set,
/// [`verify_pipe_server`] before returning it. A server that fails that check
/// is refused at once; retrying would reach the same server.
pub async fn connect_endpoint<O: PipeOs + ?Sized>(
    os: &O,
    path: &Path,
    verify_server: bool,
) -> io::Result<O::Client> {
    let name = endpoint_pipe_name(os, path)?;
    let mut last_error: Option<io::Error> = None;
    for _ in 0..OPEN_ATTEMPTS {
        match os.open_client(&name) {
            Ok(client) => {
                if verify_server {
                    verify_pipe_server(os, &client, &name)?;
                }
                return Ok(client);
            }
            Err(error) => {
                last_error = Some(error);
                tokio::time::sleep(OPEN_RETRY_DELAY).await;
            }
        }
    }
    Err(last_error.unwrap_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("failed to connect to the named pipe {name}"),
        )
    }))
}

#[cfg(windows)]
pub use windows::WindowsPipeOs;

/// This process's user SID, as a string SID (`S-1-…`), for code that names a
/// per-user pipe itself ([`user_scoped_pipe_name`]).
#[cfg(windows)]
pub fn current_user_sid() -> io::Result<String> {
    WindowsPipeOs.current_user_sid()
}

#[cfg(windows)]
mod windows {
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::io::AsRawHandle as _;
    use std::sync::OnceLock;

    use tokio::net::windows::named_pipe::{
        ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
    };
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
        TokenUser,
    };
    use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    use super::{PipeCreateRequest, PipeOs};

    /// [`PipeOs`] on Windows: Tokio's named pipes and the Win32 security
    /// calls.
    #[derive(Debug, Clone, Copy, Default)]
    pub struct WindowsPipeOs;

    /// A handle closed on drop.
    struct OwnedHandle(HANDLE);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            // SAFETY: the handle is owned here and closed exactly once.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// Memory the system allocated with `LocalAlloc`, freed on drop.
    struct LocalMemory(*mut c_void);

    impl Drop for LocalMemory {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: allocated by the system for this process and freed
                // exactly once.
                unsafe { LocalFree(self.0) };
            }
        }
    }

    /// The user SID of the token of `process`, as a string SID: the
    /// `TokenUser` class of `GetTokenInformation`
    /// (<https://learn.microsoft.com/en-us/windows/win32/api/securitybaseapi/nf-securitybaseapi-gettokeninformation>).
    fn token_user_sid(process: HANDLE) -> io::Result<String> {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: `process` is a process handle with
        // `PROCESS_QUERY_LIMITED_INFORMATION` (or this process's
        // pseudo-handle); `token` is an out parameter.
        if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = OwnedHandle(token);
        let mut needed = 0_u32;
        // SAFETY: the documented size probe (null buffer, zero length).
        unsafe { GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &mut needed) };
        if needed == 0 {
            return Err(io::Error::last_os_error());
        }
        // `u64` units keep the buffer aligned for `TOKEN_USER`.
        let mut buffer = vec![0_u64; (needed as usize).div_ceil(8)];
        // SAFETY: the buffer holds at least `needed` bytes.
        let ok = unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                needed,
                &mut needed,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the buffer now holds an aligned `TOKEN_USER` whose SID
        // points into the buffer, which outlives the conversion.
        let sid = unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid };
        let mut text: *mut u16 = std::ptr::null_mut();
        // SAFETY: a valid SID; `text` is allocated by the system and freed
        // below.
        if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let text = LocalMemory(text.cast());
        let text: *const u16 = text.0.cast();
        let mut len = 0;
        // SAFETY: `ConvertSidToStringSidW` returns a NUL-terminated string.
        while unsafe { *text.add(len) } != 0 {
            len += 1;
        }
        // SAFETY: `len` UTF-16 units precede the terminator.
        let units = unsafe { std::slice::from_raw_parts(text, len) };
        String::from_utf16(units).map_err(|_| io::Error::other("the SID is not UTF-16 text"))
    }

    impl PipeOs for WindowsPipeOs {
        type Server = NamedPipeServer;
        type Client = NamedPipeClient;

        fn create_pipe(&self, request: &PipeCreateRequest) -> io::Result<NamedPipeServer> {
            let wide: Vec<u16> = request.sddl.encode_utf16().chain(std::iter::once(0)).collect();
            let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            // SAFETY: `wide` is NUL-terminated; the descriptor is allocated by
            // the system and freed when `descriptor` drops, after the call
            // below.
            let ok = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    wide.as_ptr(),
                    SDDL_REVISION_1,
                    &mut descriptor,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            let descriptor = LocalMemory(descriptor);
            let mut attributes = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor.0,
                // Never inheritable: no process this one starts gets it.
                bInheritHandle: 0,
            };
            // SAFETY: `attributes` and the descriptor it points at outlive
            // the call.
            unsafe {
                ServerOptions::new()
                    .first_pipe_instance(request.first_instance)
                    .reject_remote_clients(request.reject_remote_clients)
                    .create_with_security_attributes_raw(
                        &request.name,
                        std::ptr::from_mut(&mut attributes).cast(),
                    )
            }
        }

        fn open_client(&self, name: &str) -> io::Result<NamedPipeClient> {
            // Tokio opens with `SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION`:
            // the server can identify the client but never impersonate it.
            ClientOptions::new().open(name)
        }

        fn server_process_id(&self, client: &NamedPipeClient) -> io::Result<u32> {
            let mut pid = 0_u32;
            // SAFETY: the client's open handle; `pid` is an out parameter
            // (https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getnamedpipeserverprocessid).
            if unsafe { GetNamedPipeServerProcessId(client.as_raw_handle(), &mut pid) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(pid)
        }

        fn process_user_sid(&self, pid: u32) -> io::Result<String> {
            // SAFETY: plain call; the handle is closed by `OwnedHandle`.
            let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            if process.is_null() {
                return Err(io::Error::last_os_error());
            }
            let process = OwnedHandle(process);
            token_user_sid(process.0)
        }

        fn current_user_sid(&self) -> io::Result<String> {
            // A process's primary token keeps its user for its lifetime
            // (impersonation changes a thread's token, not this one), so the
            // first answer is kept.
            static CURRENT: OnceLock<String> = OnceLock::new();
            if let Some(sid) = CURRENT.get() {
                return Ok(sid.clone());
            }
            // SAFETY: the pseudo-handle of this process, never closed.
            let sid = token_user_sid(unsafe { GetCurrentProcess() })?;
            Ok(CURRENT.get_or_init(|| sid).clone())
        }
    }
}

#[cfg(test)]
pub(crate) mod fake {
    //! A [`PipeOs`] that records what it is asked and answers from a table.

    use super::{PipeCreateRequest, PipeOs};
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet};
    use std::io;
    use std::rc::Rc;

    /// The SID the fake's own process runs as.
    pub const OWN_SID: &str = "S-1-5-21-1111111111-2222222222-3333333333-1001";
    /// Another local account's SID.
    pub const OTHER_SID: &str = "S-1-5-21-1111111111-2222222222-3333333333-1002";

    /// A server instance: which request created it.
    #[derive(Debug)]
    pub struct FakeServer {
        pub request: PipeCreateRequest,
    }

    /// A client end: the pipe it opened, and everything written to it, which
    /// the fake keeps after the client is dropped.
    #[derive(Debug)]
    pub struct FakeClient {
        pub name: String,
        pub written: Rc<RefCell<Vec<u8>>>,
    }

    impl FakeClient {
        pub fn write(&self, bytes: &[u8]) {
            self.written.borrow_mut().extend_from_slice(bytes);
        }
    }

    #[derive(Default)]
    pub struct FakePipeOs {
        /// Every create request, in order, failed ones included.
        pub created: RefCell<Vec<PipeCreateRequest>>,
        /// Names held by another process: a first instance of one fails with
        /// `ERROR_ACCESS_DENIED`, as `CreateNamedPipeW` does.
        pub held_elsewhere: HashSet<String>,
        /// The server process each pipe name's clients reach.
        pub server_pid: HashMap<String, u32>,
        /// Each process's user SID; a process missing here cannot be opened
        /// (`ERROR_ACCESS_DENIED`, as `OpenProcess` fails for another
        /// account's process).
        pub process_sids: HashMap<u32, String>,
        /// The bytes written to every client opened, by name.
        pub written: RefCell<HashMap<String, Rc<RefCell<Vec<u8>>>>>,
    }

    /// The pid the fake's own process has.
    pub const OWN_PID: u32 = 4100;
    /// A pid of a process of this user that serves pipes.
    pub const SAME_USER_SERVER_PID: u32 = 4200;
    /// A pid of another account's process that serves pipes.
    pub const OTHER_USER_SERVER_PID: u32 = 4300;

    impl FakePipeOs {
        pub fn new() -> Self {
            let mut fake = Self::default();
            fake.process_sids.insert(OWN_PID, OWN_SID.to_string());
            fake.process_sids.insert(SAME_USER_SERVER_PID, OWN_SID.to_string());
            fake.process_sids.insert(OTHER_USER_SERVER_PID, OTHER_SID.to_string());
            fake
        }

        /// What was written to the clients of `name`.
        pub fn written_to(&self, name: &str) -> Vec<u8> {
            self.written
                .borrow()
                .get(name)
                .map(|bytes| bytes.borrow().clone())
                .unwrap_or_default()
        }
    }

    /// `ERROR_ACCESS_DENIED`, as Rust reports it on Windows. Built from its
    /// kind, because the raw code means something else on other platforms.
    fn access_denied() -> io::Error {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Access is denied. (os error 5)",
        )
    }

    /// `ERROR_FILE_NOT_FOUND`, as Rust reports it on Windows.
    fn not_found() -> io::Error {
        io::Error::new(
            io::ErrorKind::NotFound,
            "The system cannot find the file specified. (os error 2)",
        )
    }

    impl PipeOs for FakePipeOs {
        type Server = FakeServer;
        type Client = FakeClient;

        fn create_pipe(&self, request: &PipeCreateRequest) -> io::Result<FakeServer> {
            self.created.borrow_mut().push(request.clone());
            if request.first_instance && self.held_elsewhere.contains(&request.name) {
                return Err(access_denied());
            }
            Ok(FakeServer {
                request: request.clone(),
            })
        }

        fn open_client(&self, name: &str) -> io::Result<FakeClient> {
            if !self.server_pid.contains_key(name) {
                return Err(not_found());
            }
            let written = self.written.borrow_mut().entry(name.to_string()).or_default().clone();
            Ok(FakeClient {
                name: name.to_string(),
                written,
            })
        }

        fn server_process_id(&self, client: &FakeClient) -> io::Result<u32> {
            self.server_pid.get(&client.name).copied().ok_or_else(not_found)
        }

        fn process_user_sid(&self, pid: u32) -> io::Result<String> {
            self.process_sids.get(&pid).cloned().ok_or_else(access_denied)
        }

        fn current_user_sid(&self) -> io::Result<String> {
            self.process_user_sid(OWN_PID)
        }
    }
}

#[cfg(test)]
mod pipe_tests {
    //! The Windows pipe policy, through [`fake::FakePipeOs`]: these run on
    //! every platform.

    use super::fake::{
        FakePipeOs, OTHER_SID, OTHER_USER_SERVER_PID, OWN_SID, SAME_USER_SERVER_PID,
    };
    use super::*;

    const DAEMON_SOCKET: &str = r"C:\Users\alice\AppData\Local\AgentHarbor\daemon.sock";

    /// Split an SDDL DACL (`D:<flags>(<ace>)(<ace>)…`) into its flags and
    /// entries, failing the test on any other shape.
    fn dacl_of(sddl: &str) -> (String, Vec<String>) {
        let dacl = sddl.split_once("D:").expect("the descriptor has a DACL").1;
        let (flags, mut rest) = dacl.split_at(dacl.find('(').expect("the DACL has entries"));
        let mut entries = Vec::new();
        while let Some(inner) = rest.strip_prefix('(') {
            let (entry, tail) = inner.split_once(')').expect("a closed entry");
            entries.push(entry.to_string());
            rest = tail;
        }
        assert!(
            rest.is_empty(),
            "nothing may follow the DACL entries: {rest:?}"
        );
        (flags.to_string(), entries)
    }

    /// Every instance a listener creates, the first and each later one, is
    /// owned by the user, has a protected DACL that allows exactly the user
    /// and LocalSystem, and rejects remote clients; only the first instance
    /// creates the name (`FILE_FLAG_FIRST_PIPE_INSTANCE`).
    #[test]
    fn pipe_instances_get_an_owner_and_system_only_protected_dacl_and_reject_remote_clients() {
        let os = FakePipeOs::new();
        let name = endpoint_pipe_name(&os, Path::new(DAEMON_SOCKET)).expect("name");
        let first = create_owner_only_pipe(&os, &name, true).expect("first instance");
        let next = create_owner_only_pipe(&os, &name, false).expect("next instance");

        let created = os.created.borrow();
        assert_eq!(created.len(), 2);
        assert_eq!([&first.request, &next.request], [&created[0], &created[1]]);
        for (index, request) in created.iter().enumerate() {
            assert_eq!(request.name, name);
            assert_eq!(request.first_instance, index == 0, "{request:?}");
            assert!(request.reject_remote_clients, "{request:?}");
            assert!(
                request.sddl.starts_with(&format!("O:{OWN_SID}D:")),
                "the user must own the pipe: {}",
                request.sddl
            );
            let (flags, entries) = dacl_of(&request.sddl);
            assert_eq!(flags, "P", "the DACL must be protected and nothing else");
            assert_eq!(
                entries,
                vec![format!("A;;GA;;;{OWN_SID}"), "A;;GA;;;SY".to_string()],
                "exactly the user and LocalSystem may open the pipe"
            );
        }
    }

    /// When the first instance cannot be created, another process holds the
    /// name: the listener refuses, says why, and tries nothing else.
    #[test]
    fn a_first_instance_failure_is_refused_as_a_possible_squatter_with_no_fallback() {
        let mut os = FakePipeOs::new();
        let name = endpoint_pipe_name(&os, Path::new(DAEMON_SOCKET)).expect("name");
        os.held_elsewhere.insert(name.clone());

        let error =
            create_owner_only_pipe(&os, &name, true).expect_err("a held name must be refused");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
        let message = error.to_string();
        assert!(
            message.contains("another process already holds the name")
                && message.contains("squatting")
                && message.contains(&name),
            "the refusal must name the pipe and the possible squatter: {message}"
        );
        let created = os.created.borrow();
        assert_eq!(
            created.len(),
            1,
            "no second attempt (without the flag, or under another name): {created:?}"
        );
        assert!(created[0].first_instance);
    }

    /// A pipe name derived from a path carries the user's SID, so another
    /// account's endpoint at the same path has another name; a literal pipe
    /// name is kept as it is.
    #[test]
    fn pipe_names_derived_from_paths_include_the_user_sid() {
        let os = FakePipeOs::new();
        let name = endpoint_pipe_name(&os, Path::new(DAEMON_SOCKET)).expect("name");
        assert_eq!(
            name,
            format!(r"\\.\pipe\C--Users-alice-AppData-Local-AgentHarbor-daemon.sock.{OWN_SID}")
        );
        let other = user_scoped_pipe_name(&sanitize_pipe_component(DAEMON_SOCKET), OTHER_SID)
            .expect("other user's name");
        assert_ne!(name, other, "two accounts never share an endpoint name");
        assert!(other.ends_with(OTHER_SID));

        let literal = format!(r"\\.\pipe\agent-harbor-task-manager.{OWN_SID}");
        assert_eq!(
            endpoint_pipe_name(&os, Path::new(&literal)).expect("literal"),
            literal,
            "a literal pipe name is the caller's and is kept"
        );
    }

    /// A name that would exceed the 256-character limit keeps the SID and a
    /// digest of the whole path, so it fits and long paths stay distinct.
    #[test]
    fn an_overlong_pipe_name_is_shortened_keeping_the_sid_and_a_digest() {
        let long_a = format!(r"C:\{}\a\daemon.sock", "x".repeat(300));
        let long_b = format!(r"C:\{}\b\daemon.sock", "x".repeat(300));
        let a = user_scoped_pipe_name(&sanitize_pipe_component(&long_a), OWN_SID).expect("a");
        let b = user_scoped_pipe_name(&sanitize_pipe_component(&long_b), OWN_SID).expect("b");
        assert!(a.len() <= MAX_PIPE_NAME_LEN && b.len() <= MAX_PIPE_NAME_LEN);
        assert!(
            a.starts_with(PIPE_PREFIX) && a.ends_with(&format!(".{OWN_SID}")),
            "{a}"
        );
        assert_ne!(a, b, "the digest keeps two long paths apart");
        assert_eq!(
            a,
            user_scoped_pipe_name(&sanitize_pipe_component(&long_a), OWN_SID).expect("again"),
            "the name is deterministic"
        );
    }

    #[test]
    fn invalid_sids_and_components_are_refused() {
        assert!(owner_only_pipe_sddl("Everyone").is_err());
        assert!(owner_only_pipe_sddl("S-1-").is_err());
        assert!(owner_only_pipe_sddl("S-1-5-21-1)(A;;GA;;;WD").is_err());
        assert!(user_scoped_pipe_name("", OWN_SID).is_err());
        assert!(user_scoped_pipe_name(r"a\b", OWN_SID).is_err());
        assert!(user_scoped_pipe_name("daemon.sock", "WD").is_err());
    }

    /// A trusted client refuses a pipe served by another account (or by a
    /// process it cannot identify) before it is handed the client end, so
    /// nothing reaches that server.
    #[tokio::test]
    async fn a_trusted_client_refuses_a_server_of_another_user_before_sending() {
        let mut os = FakePipeOs::new();
        let name = endpoint_pipe_name(&os, Path::new(DAEMON_SOCKET)).expect("name");
        os.server_pid.insert(name.clone(), OTHER_USER_SERVER_PID);

        let error = connect_endpoint(&os, Path::new(DAEMON_SOCKET), true)
            .await
            .expect_err("another account's server must be refused");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
        assert!(
            error.to_string().contains(OTHER_SID),
            "the refusal names the server's user: {error}"
        );
        assert!(
            os.written_to(&name).is_empty(),
            "nothing may reach the server"
        );

        // A server whose process this user cannot open is not trusted either.
        os.server_pid.insert(name.clone(), 4999);
        let error = connect_endpoint(&os, Path::new(DAEMON_SOCKET), true)
            .await
            .expect_err("an unidentifiable server must be refused");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
        assert!(
            os.written_to(&name).is_empty(),
            "nothing may reach the server"
        );
    }

    /// The control: a pipe served by a process of this user is accepted, and
    /// what the client writes reaches it.
    #[tokio::test]
    async fn a_trusted_client_accepts_a_server_of_its_own_user() {
        let mut os = FakePipeOs::new();
        let name = endpoint_pipe_name(&os, Path::new(DAEMON_SOCKET)).expect("name");
        os.server_pid.insert(name.clone(), SAME_USER_SERVER_PID);

        let client = connect_endpoint(&os, Path::new(DAEMON_SOCKET), true)
            .await
            .expect("a same-user server is trusted");
        client.write(b"hello");
        assert_eq!(os.written_to(&name), b"hello");
    }
}
