// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M13 — `ah server run-as-user`: the Windows counterpart of
//! `ah server drop-privs-exec`.
//!
//! # Why a wrapper subcommand and not an in-process API
//!
//! For exactly the reason the Unix side gives, plus one more.
//!
//! The Unix reason: the recorder spawns through `portable_pty`, which
//! installs its own `pre_exec` hook, and Rust's `Command::pre_exec`
//! overwrites rather than chains — so the identity switch cannot be a
//! hook, it has to be a tiny wrapper process that switches and then
//! becomes the target.
//!
//! The Windows reason is stronger: there is no fork/exec at all. An
//! identity switch *is* a process creation
//! ([`CreateProcessAsUserW`]), so it cannot be expressed as a
//! modification of a `std::process::Command` — `Command` will always
//! call `CreateProcessW` with the caller's token. Rather than fork the
//! recorder's Windows piped backend into a second, token-aware spawn
//! path (and a second, token-aware `ChildKiller`, and a second stdio
//! pumping implementation), the recorder keeps spawning
//! `std::process::Command` exactly as it does today — it just spawns
//! *this wrapper*, which inherits the recorder's three std handles,
//! creates the real agent under the resolved user's token with those
//! same handles, waits, and exits with the agent's code.
//!
//! Everything downstream — the pipes, the reader threads, the `.ahr`
//! writer, the follower socket, the child killer — is byte-identical to
//! the pre-M13 path.
//!
//! # What the wrapper does, in order
//!
//! 1. **Obtain a primary token for the target user, with no stored
//!    credential.** [`WTSEnumerateSessionsW`] finds the user's existing
//!    logon session; [`WTSQueryUserToken`] hands back their token (this
//!    is the call that needs `SE_TCB_NAME`, which LocalSystem holds and
//!    an ordinary Administrator does not); [`DuplicateTokenEx`] turns it
//!    into a *primary* token, which is what `CreateProcessAsUserW`
//!    requires.
//!
//!    There is deliberately no `LogonUser` fallback. `LogonUser` needs a
//!    password, M13's decided resolution has no source that supplies
//!    one, and adding a credential store to reach a *less* certain
//!    identity would be a step backwards. When there is no logon session
//!    the wrapper fails closed.
//!
//! 2. **Load the user's profile.** [`LoadUserProfileW`] mounts
//!    `HKEY_CURRENT_USER` for the token. Without it every
//!    home-directory equivalent — `%USERPROFILE%`, `%APPDATA%`,
//!    `%LOCALAPPDATA%` — resolves against the *service account's* hive,
//!    and the agent's state (`~/.claude`, `~/.codex`, …) lands in
//!    `C:\Windows\System32\config\systemprofile`. That is precisely the
//!    failure M13's "the user's profile is loaded" deliverable names.
//!
//! 3. **Build the child's environment from that profile.**
//!    [`CreateEnvironmentBlock`] produces the user's environment, then
//!    the caller's explicit `--env` entries (the recorder's MITM proxy
//!    variables, `PWD`, …) are merged on top. Merging in that order
//!    means the user's `%USERPROFILE%` wins over the service's, and the
//!    recorder's per-session variables still win over both.
//!
//! 4. **Check the workspace is readable *as the user*.** A LocalSystem
//!    process can read nearly anything, so asking it whether the path is
//!    readable would always answer yes. The wrapper impersonates the
//!    token first, then asks. A failure is fatal and names the user and
//!    the path.
//!
//! 5. **Create the process, in a job object.** `CREATE_SUSPENDED` →
//!    [`AssignProcessToJobObject`] → `ResumeThread`, with the job
//!    carrying `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. The recorder's
//!    `ChildKiller` kills the *wrapper*; without the job the agent would
//!    survive as an orphan running under a user's identity, which is the
//!    worst of both worlds.
//!
//! 6. **Wait and propagate.** The wrapper exits with the agent's exit
//!    code, so `AgentExitPayload` is unchanged.
//!
//! # Window station and desktop
//!
//! The token comes from an interactive logon session, so
//! `winsta0\default` in that session is the target user's own station
//! and desktop and needs no extra grant. `lpDesktop` is set explicitly
//! rather than left NULL because a NULL `lpDesktop` inherits the
//! *service's* station (`Service-0x0-3e7$`), where the user's token has
//! no access.

// The module is already declared `#[cfg(windows)]` in `server/mod.rs`; an
// inner `#![cfg(windows)]` here would be a redundant duplicate.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Args;
use tracing::{info, warn};

use windows_sys::Win32::Foundation::{
    CloseHandle, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, LocalFree,
    SetHandleInformation, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
use windows_sys::Win32::Security::{
    DuplicateTokenEx, ImpersonateLoggedOnUser, LookupAccountSidW, OWNER_SECURITY_INFORMATION, PSID,
    RevertToSelf, SID_NAME_USE, SecurityImpersonation, TOKEN_ALL_ACCESS, TokenPrimary,
};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::RemoteDesktop::{
    WTS_CURRENT_SERVER_HANDLE, WTS_SESSION_INFOW, WTSEnumerateSessionsW, WTSFreeMemory,
    WTSGetActiveConsoleSessionId, WTSQuerySessionInformationW, WTSQueryUserToken, WTSUserName,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NEW_PROCESS_GROUP, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW,
    GetExitCodeProcess, INFINITE, PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES,
    STARTUPINFOW, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{LoadUserProfileW, PROFILEINFOW, UnloadUserProfile};

use crate::service::quote_arg;

/// RAII wrapper for a Win32 `HANDLE` closed with `CloseHandle`.
#[derive(Debug)]
struct OwnedHandle(HANDLE);

impl OwnedHandle {
    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe { CloseHandle(self.0) };
        }
    }
}

/// Encode a Rust string as a NUL-terminated UTF-16 buffer for the `*W`
/// entry points.
fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
    value.as_ref().encode_wide().chain(std::iter::once(0)).collect()
}

/// Decode a NUL-terminated UTF-16 buffer returned by Win32.
///
/// # Safety
/// `ptr` must point at a NUL-terminated UTF-16 string that stays valid
/// for the duration of the call.
unsafe fn from_wide_nul(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while unsafe { *ptr.add(len) } != 0 {
        len += 1;
    }
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(ptr, len) })
}

/// Strip an optional `DOMAIN\` prefix so a configured
/// `agent-session-user` may be written either way and still match what
/// the session table reports.
fn bare_account_name(user: &str) -> &str {
    user.rsplit_once('\\').map(|(_, name)| name).unwrap_or(user)
}

/// `a` and `b` name the same account, ignoring case and any domain
/// qualifier. Windows account names are case-insensitive.
fn same_account(a: &str, b: &str) -> bool {
    bare_account_name(a).eq_ignore_ascii_case(bare_account_name(b))
}

/// The user logged into this machine's active console session, as
/// `DOMAIN\name` when a domain is reported.
///
/// Credential-free: it reads the session table, it authenticates nobody.
/// `None` when there is no active console session (a headless server
/// with everyone logged off).
pub fn active_console_user() -> Option<String> {
    let session_id = unsafe { WTSGetActiveConsoleSessionId() };
    if session_id == u32::MAX {
        return None;
    }
    session_user_name(session_id)
}

/// The account name attached to a WTS session, or `None` when the
/// session has no user (the listener / login screen sessions report an
/// empty name).
fn session_user_name(session_id: u32) -> Option<String> {
    unsafe {
        let mut buffer: *mut u16 = std::ptr::null_mut();
        let mut bytes: u32 = 0;
        if WTSQuerySessionInformationW(
            WTS_CURRENT_SERVER_HANDLE,
            session_id,
            WTSUserName,
            &mut buffer,
            &mut bytes,
        ) == 0
        {
            return None;
        }
        let name = from_wide_nul(buffer);
        WTSFreeMemory(buffer.cast());
        if name.trim().is_empty() {
            None
        } else {
            Some(name)
        }
    }
}

/// Find the WTS session id of an existing logon session belonging to
/// `user`.
///
/// This is the whole of "no stored credential": the user is already
/// logged on, so their token exists and only has to be located.
fn session_id_for_user(user: &str) -> Option<u32> {
    unsafe {
        let mut sessions: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
        let mut count: u32 = 0;
        if WTSEnumerateSessionsW(WTS_CURRENT_SERVER_HANDLE, 0, 1, &mut sessions, &mut count) == 0 {
            return None;
        }
        let slice = std::slice::from_raw_parts(sessions, count as usize);
        let mut found = None;
        for entry in slice {
            if let Some(name) = session_user_name(entry.SessionId) {
                if same_account(&name, user) {
                    found = Some(entry.SessionId);
                    break;
                }
            }
        }
        WTSFreeMemory(sessions.cast());
        found
    }
}

/// Obtain a **primary** token for `user` without any stored credential.
///
/// `WTSQueryUserToken` requires `SE_TCB_NAME`, which LocalSystem holds
/// and an ordinary Administrator does not — so this succeeds inside the
/// service (which is the case M13 exists for) and fails with a precise
/// diagnostic when a developer runs the wrapper by hand.
fn primary_token_for_user(user: &str) -> std::result::Result<OwnedHandle, String> {
    let session_id = session_id_for_user(user).ok_or_else(|| {
        format!(
            "no interactive logon session on this host belongs to '{user}'. \
             M13 obtains a token by duplicating an existing session's, which needs \
             no stored credential — but it does need the user to be logged on. \
             Failing closed rather than running the agent as the service account."
        )
    })?;
    unsafe {
        let mut session_token: HANDLE = std::ptr::null_mut();
        if WTSQueryUserToken(session_id, &mut session_token) == 0 {
            let err = std::io::Error::last_os_error();
            return Err(format!(
                "WTSQueryUserToken(session {session_id}) for '{user}' failed: {err}. \
                 This call requires SE_TCB_NAME, which LocalSystem holds and an ordinary \
                 Administrator does not — running `ah server run-as-user` outside the \
                 service will always fail here."
            ));
        }
        let session_token = OwnedHandle(session_token);
        let mut primary: HANDLE = std::ptr::null_mut();
        if DuplicateTokenEx(
            session_token.raw(),
            TOKEN_ALL_ACCESS,
            std::ptr::null(),
            SecurityImpersonation,
            TokenPrimary,
            &mut primary,
        ) == 0
        {
            let err = std::io::Error::last_os_error();
            return Err(format!(
                "DuplicateTokenEx to a primary token for '{user}' failed: {err}"
            ));
        }
        Ok(OwnedHandle(primary))
    }
}

/// The account that owns `path`, as `DOMAIN\name`.
///
/// This is source 3's probe: for a remote request there is no local
/// logon session to duplicate, so the owner of the workspace is the best
/// available guess.
pub fn path_owner_account(path: &Path) -> Option<String> {
    unsafe {
        let wide_path = wide(path);
        let mut owner: PSID = std::ptr::null_mut();
        let mut descriptor = std::ptr::null_mut();
        let rc = GetNamedSecurityInfoW(
            wide_path.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut descriptor,
        );
        if rc != 0 || owner.is_null() {
            return None;
        }
        let resolved = account_name_for_sid(owner);
        if !descriptor.is_null() {
            LocalFree(descriptor.cast());
        }
        resolved
    }
}

/// Resolve a SID to `DOMAIN\name`.
///
/// # Safety
/// `sid` must be a valid SID pointer.
unsafe fn account_name_for_sid(sid: PSID) -> Option<String> {
    unsafe {
        let mut name_len: u32 = 0;
        let mut domain_len: u32 = 0;
        let mut use_kind: SID_NAME_USE = 0;
        // First call sizes the two buffers; it is expected to fail.
        LookupAccountSidW(
            std::ptr::null(),
            sid,
            std::ptr::null_mut(),
            &mut name_len,
            std::ptr::null_mut(),
            &mut domain_len,
            &mut use_kind,
        );
        if name_len == 0 {
            return None;
        }
        let mut name = vec![0u16; name_len as usize];
        let mut domain = vec![0u16; domain_len.max(1) as usize];
        if LookupAccountSidW(
            std::ptr::null(),
            sid,
            name.as_mut_ptr(),
            &mut name_len,
            domain.as_mut_ptr(),
            &mut domain_len,
            &mut use_kind,
        ) == 0
        {
            return None;
        }
        let name = String::from_utf16_lossy(&name[..name_len as usize]);
        let domain = String::from_utf16_lossy(&domain[..domain_len as usize]);
        if domain.is_empty() {
            Some(name)
        } else {
            Some(format!("{domain}\\{name}"))
        }
    }
}

/// Can `user` read `path`? Asked **as the user**, by impersonating a
/// token obtained the same credential-free way the spawn will obtain it.
///
/// Returns `Err(detail)` with the OS-level reason, which the caller
/// turns into `SessionIdentityError::WorkspaceUnreadable` naming both the
/// user and the path.
///
/// A host where the token cannot be obtained at all (no logon session,
/// no `SE_TCB_NAME`) reports `Ok(())`: the *spawn* will fail closed on
/// the same condition with a better message, and returning an error here
/// would mislabel "cannot check" as "cannot read".
pub fn read_check_as_user(user: &str, path: &Path) -> std::result::Result<(), String> {
    let token = match primary_token_for_user(user) {
        Ok(token) => token,
        Err(reason) => {
            warn!(
                component = "run-as-user",
                user = %user,
                path = %path.display(),
                reason = %reason,
                "M13: could not obtain a token to check workspace readability as the user; \
                 deferring the decision to the spawn, which fails closed on the same condition"
            );
            return Ok(());
        }
    };
    unsafe {
        if ImpersonateLoggedOnUser(token.raw()) == 0 {
            let err = std::io::Error::last_os_error();
            return Err(format!("ImpersonateLoggedOnUser failed: {err}"));
        }
    }
    let probe = if path.is_dir() {
        std::fs::read_dir(path).map(|_| ())
    } else {
        std::fs::File::open(path).map(|_| ())
    };
    unsafe {
        RevertToSelf();
    }
    probe.map_err(|err| err.to_string())
}

/// Whether `path` can be opened (a directory listed, a file opened for
/// reading) as `user`, asked by impersonating a token obtained the same
/// credential-free way the spawn obtains it.
///
/// `None` when no token can be obtained (no logon session, no
/// `SE_TCB_NAME`): the question cannot be asked, and the spawn as that user
/// fails closed on the same condition.
pub fn readable_as_user(user: &str, path: &Path) -> Option<bool> {
    let token = primary_token_for_user(user).ok()?;
    unsafe {
        if ImpersonateLoggedOnUser(token.raw()) == 0 {
            return None;
        }
    }
    let probe = if path.is_dir() {
        std::fs::read_dir(path).map(|_| ())
    } else {
        std::fs::File::open(path).map(|_| ())
    };
    unsafe {
        RevertToSelf();
    }
    Some(probe.is_ok())
}

/// Whether `user` (`alice` or `DOMAIN\alice`) names the account this process
/// runs as, compared by SID: a name the account database does not know is
/// not this process's account.
pub fn is_this_process_account(user: &str) -> bool {
    use windows_sys::Win32::Security::{
        EqualSid, GetTokenInformation, LookupAccountNameW, TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let user = user.trim();
    if user.is_empty() {
        return false;
    }
    unsafe {
        // The configured account's SID. The first call sizes both buffers and
        // is expected to fail.
        let wide_user = wide(user);
        let mut sid_len: u32 = 0;
        let mut domain_len: u32 = 0;
        let mut use_kind: SID_NAME_USE = 0;
        LookupAccountNameW(
            std::ptr::null(),
            wide_user.as_ptr(),
            std::ptr::null_mut(),
            &mut sid_len,
            std::ptr::null_mut(),
            &mut domain_len,
            &mut use_kind,
        );
        if sid_len == 0 {
            return false;
        }
        let mut sid = vec![0u8; sid_len as usize];
        let mut domain = vec![0u16; domain_len.max(1) as usize];
        if LookupAccountNameW(
            std::ptr::null(),
            wide_user.as_ptr(),
            sid.as_mut_ptr().cast(),
            &mut sid_len,
            domain.as_mut_ptr(),
            &mut domain_len,
            &mut use_kind,
        ) == 0
        {
            return false;
        }
        // This process's account.
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let token = OwnedHandle(token);
        let mut needed: u32 = 0;
        GetTokenInformation(token.raw(), TokenUser, std::ptr::null_mut(), 0, &mut needed);
        if needed == 0 {
            return false;
        }
        // `u64` storage keeps the `TOKEN_USER` header aligned.
        let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
        if GetTokenInformation(
            token.raw(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            needed,
            &mut needed,
        ) == 0
        {
            return false;
        }
        let token_user = &*(buffer.as_ptr().cast::<TOKEN_USER>());
        EqualSid(sid.as_mut_ptr().cast(), token_user.User.Sid) != 0
    }
}

/// Map the `--identity-source` tag back onto the enum, for the diagnostic.
///
/// The flag is informational to the wrapper, so an unrecognised value is not an
/// error: it falls back to `Configured`, the tag's own default.
fn identity_source_tag_to_source(tag: &str) -> ah_core::session_identity::SessionIdentitySource {
    use ah_core::session_identity::SessionIdentitySource;
    match tag.trim() {
        "local-requester" => SessionIdentitySource::LocalRequester,
        "inferred-from-workspace" => SessionIdentitySource::InferredFromWorkspace,
        _ => SessionIdentitySource::Configured,
    }
}

/// `ah server run-as-user` — internal helper, hidden from `--help`.
#[derive(Debug, Clone, Args)]
pub struct RunAsUserArgs {
    /// Target account name (`alice` or `DOMAIN\alice`). A primary token
    /// is obtained by duplicating this user's existing logon session —
    /// no password is read, stored or required.
    #[arg(long = "user", short = 'u')]
    pub user: String,

    /// Which of M13's three identity sources produced `--user`. Recorded
    /// in the log so an operator can tell how much to trust it; purely
    /// informational to the wrapper itself.
    #[arg(long = "identity-source", default_value = "configured")]
    pub identity_source: String,

    /// Working directory for the spawned child.
    #[arg(long = "cwd")]
    pub cwd: Option<PathBuf>,

    /// Workspace path to check for readability **as the target user**
    /// before spawning. When the user cannot read it the wrapper fails
    /// closed with a diagnostic naming both, rather than letting the
    /// session succeed on the service account's rights.
    #[arg(long = "workspace")]
    pub workspace: Option<PathBuf>,

    /// Additional `KEY=VALUE` entries merged on top of the user's own
    /// environment block. Repeatable.
    #[arg(long = "env")]
    pub env: Vec<String>,

    /// The binary and its arguments. Separate with `--`.
    #[arg(trailing_var_arg = true, required = true)]
    pub command: Vec<String>,
}

impl RunAsUserArgs {
    pub async fn run(self) -> Result<()> {
        self.run_sync()
    }

    /// Synchronous implementation. Never returns on success: the wrapper
    /// exits with the child's exit code so the recorder observes exactly
    /// the status the agent produced.
    pub fn run_sync(self) -> Result<()> {
        if self.command.is_empty() {
            bail!("run-as-user: command is empty");
        }

        // M13: the wrapper is the privilege boundary, so it asks the question
        // itself rather than trusting its caller to have asked. `--user SYSTEM`
        // used to fail late and incidentally — no WTS logon session belongs to
        // a service account, so the token lookup happened to fail — and
        // `BUILTIN\Administrators` failed with "no logon session for that
        // name" when the real fault is that it is a GROUP. Both are now
        // refused up front, by name, with a diagnostic that says which.
        if let Some(principal) = ah_core::session_identity::privileged_principal(&self.user) {
            bail!(
                "{}",
                ah_core::session_identity::SessionIdentityError::PrivilegedIdentityRefused {
                    user: self.user.clone(),
                    source: identity_source_tag_to_source(&self.identity_source),
                    principal,
                }
            );
        }

        let token = primary_token_for_user(&self.user)
            .map_err(|reason| anyhow::anyhow!("run-as-user: {reason}"))?;

        // Deliverable: "A workspace path the resolved user cannot read
        // fails closed, with a diagnostic naming the user and the path."
        if let Some(workspace) = self.workspace.as_deref() {
            if let Err(detail) = read_check_as_user(&self.user, workspace) {
                bail!(
                    "M13: resolved session user '{}' cannot read the workspace at '{}': \
                     {detail}. Failing closed rather than running the session with the \
                     elevated rights of the service account.",
                    self.user,
                    workspace.display()
                );
            }
        }

        // Deliverable: "The user's profile is loaded, so agent state
        // lands in their home rather than the service account's."
        let mut user_wide = wide(bare_account_name(&self.user));
        let mut profile = PROFILEINFOW {
            dwSize: std::mem::size_of::<PROFILEINFOW>() as u32,
            lpUserName: user_wide.as_mut_ptr(),
            ..Default::default()
        };
        let profile_loaded = unsafe { LoadUserProfileW(token.raw(), &mut profile) != 0 };
        if !profile_loaded {
            // Not fatal on its own — a roaming/mandatory profile can
            // refuse — but it is exactly the condition that sends agent
            // state to the wrong hive, so say so loudly.
            warn!(
                component = "run-as-user",
                user = %self.user,
                error = %std::io::Error::last_os_error(),
                "M13: LoadUserProfileW failed; %USERPROFILE%/%APPDATA% may resolve against \
                 the service account's hive and agent state may land in the wrong home"
            );
        }

        let result = self.spawn_and_wait(&token);

        if profile_loaded {
            unsafe { UnloadUserProfile(token.raw(), profile.hProfile) };
        }

        let code = result?;
        info!(
            component = "run-as-user",
            user = %self.user,
            identity_source = %self.identity_source,
            exit_code = code,
            "M13: agent process running as the resolved user exited"
        );
        std::process::exit(code as i32);
    }

    /// Create the child under `token` and wait for it. Returns the
    /// child's exit code.
    fn spawn_and_wait(&self, token: &OwnedHandle) -> Result<u32> {
        // Job object first, so the child is inside it before it runs a
        // single instruction: killing this wrapper (which is what the
        // recorder's `ChildKiller` does) must take the agent with it.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        let job = if job.is_null() {
            warn!(
                component = "run-as-user",
                error = %std::io::Error::last_os_error(),
                "M13: CreateJobObjectW failed; a killed wrapper may leave the agent orphaned"
            );
            None
        } else {
            let job = OwnedHandle(job);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
                ..unsafe { std::mem::zeroed() }
            };
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            unsafe {
                SetInformationJobObject(
                    job.raw(),
                    JobObjectExtendedLimitInformation,
                    (&raw const limits).cast(),
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
            }
            Some(job)
        };

        let environment = self.environment_block(token)?;
        let mut command_line = wide(render_command_line(&self.command));
        let cwd_wide = self.cwd.as_ref().map(wide);
        // NULL would inherit the *service's* window station
        // (`Service-0x0-3e7$`), which the user's token cannot open.
        let mut desktop = wide(r"winsta0\default");

        let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
        startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        startup.lpDesktop = desktop.as_mut_ptr();
        startup.dwFlags = STARTF_USESTDHANDLES;
        startup.hStdInput = inheritable_std_handle(STD_INPUT_HANDLE);
        startup.hStdOutput = inheritable_std_handle(STD_OUTPUT_HANDLE);
        startup.hStdError = inheritable_std_handle(STD_ERROR_HANDLE);

        let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        let created = unsafe {
            CreateProcessAsUserW(
                token.raw(),
                std::ptr::null(),
                command_line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1, // bInheritHandles — the three std handles above
                CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED | CREATE_NEW_PROCESS_GROUP,
                environment.as_ptr().cast(),
                cwd_wide.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()),
                &startup,
                &mut info,
            )
        };
        if created == 0 {
            let err = std::io::Error::last_os_error();
            bail!(
                "CreateProcessAsUserW for '{}' as user '{}' failed: {err}",
                self.command[0],
                self.user
            );
        }
        let process = OwnedHandle(info.hProcess);
        let thread = OwnedHandle(info.hThread);

        if let Some(job) = job.as_ref() {
            unsafe { AssignProcessToJobObject(job.raw(), process.raw()) };
        }
        unsafe { ResumeThread(thread.raw()) };

        info!(
            component = "run-as-user",
            user = %self.user,
            identity_source = %self.identity_source,
            pid = info.dwProcessId,
            binary = %self.command[0],
            "M13: spawned agent under the resolved user's primary token \
             (CreateProcessAsUserW), NOT the service token"
        );

        let waited = unsafe { WaitForSingleObject(process.raw(), INFINITE) };
        if waited != WAIT_OBJECT_0 {
            bail!(
                "WaitForSingleObject on the agent process returned {waited}: {}",
                std::io::Error::last_os_error()
            );
        }
        let mut code: u32 = 0;
        if unsafe { GetExitCodeProcess(process.raw(), &mut code) } == 0 {
            bail!(
                "GetExitCodeProcess failed: {}",
                std::io::Error::last_os_error()
            );
        }
        // The job is dropped (and thus closed) after the child has
        // exited, so KILL_ON_JOB_CLOSE has nothing left to kill.
        drop(job);
        Ok(code)
    }

    /// Build the child's environment.
    ///
    /// Three layers, and the order is the whole design:
    ///
    /// 1. **The user's own block**, from
    ///    [`CreateEnvironmentBlock`] against the loaded profile. This is
    ///    what makes `%USERPROFILE%`, `%APPDATA%` and `%LOCALAPPDATA%`
    ///    point at the *user's* home rather than
    ///    `C:\Windows\System32\config\systemprofile` — the reason the
    ///    profile is loaded at all.
    /// 2. **This wrapper's inherited environment**, minus
    ///    [`PROFILE_OWNED_VARS`]. The recorder sets its per-session
    ///    variables (the MITM proxy endpoints, `PWD`, the trace-shim
    ///    paths) on *this* process, and dropping them would silently
    ///    disconnect the agent from its LLM proxy and its recording — so
    ///    they must flow through. What must **not** flow through is the
    ///    service account's own home/identity variables, which is exactly
    ///    what the exclusion list is.
    /// 3. **The caller's explicit `--env` entries**, which win outright.
    ///
    /// Every merge is case-insensitive, because Windows environment
    /// variable names are: a block containing both `Path` and `PATH`
    /// would be a bug, not a merge.
    fn environment_block(&self, token: &OwnedHandle) -> Result<Vec<u16>> {
        let mut block: *mut core::ffi::c_void = std::ptr::null_mut();
        let created = unsafe { CreateEnvironmentBlock(&mut block, token.raw(), 0) };
        let mut entries: Vec<(String, String)>;
        let profile_block_available = created != 0 && !block.is_null();
        if profile_block_available {
            entries = parse_environment_block(block.cast::<u16>());
            unsafe { DestroyEnvironmentBlock(block) };
        } else {
            warn!(
                component = "run-as-user",
                user = %self.user,
                error = %std::io::Error::last_os_error(),
                "M13: CreateEnvironmentBlock failed; falling back to this process's environment, \
                 which means %USERPROFILE% may point at the service account's home"
            );
            entries = Vec::new();
        }

        // Layer 2. When the profile block is unavailable there is nothing
        // to protect, so nothing is excluded.
        for (key, value) in std::env::vars() {
            if profile_block_available && is_profile_owned_var(&key) {
                continue;
            }
            upsert_env(&mut entries, &key, &value);
        }

        // Layer 3.
        for entry in &self.env {
            let (key, value) = entry
                .split_once('=')
                .with_context(|| format!("--env '{entry}' is not KEY=VALUE"))?;
            upsert_env(&mut entries, key, value);
        }
        Ok(render_environment_block(&entries))
    }
}

/// Environment variables that must come from the **target user's**
/// loaded profile and never from the service account this wrapper is
/// running as.
///
/// Everything else the wrapper inherited is per-session context the
/// recorder deliberately put there and the agent needs.
const PROFILE_OWNED_VARS: &[&str] = &[
    "APPDATA",
    "HOME",
    "HOMEDRIVE",
    "HOMEPATH",
    "LOCALAPPDATA",
    "TEMP",
    "TMP",
    "USERDOMAIN",
    "USERDOMAIN_ROAMINGPROFILE",
    "USERNAME",
    "USERPROFILE",
];

fn is_profile_owned_var(key: &str) -> bool {
    PROFILE_OWNED_VARS.iter().any(|owned| owned.eq_ignore_ascii_case(key))
}

/// Insert or replace `key` case-insensitively.
fn upsert_env(entries: &mut Vec<(String, String)>, key: &str, value: &str) {
    entries.retain(|(existing, _)| !existing.eq_ignore_ascii_case(key));
    entries.push((key.to_string(), value.to_string()));
}

/// Mark one of this process's std handles inheritable and return it.
///
/// The recorder gave us pipe handles; the child needs the same ones so
/// its stdout/stderr land in the recorder's reader threads unchanged.
fn inheritable_std_handle(which: u32) -> HANDLE {
    unsafe {
        let handle = GetStdHandle(which);
        if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
            SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
        }
        handle
    }
}

/// Parse a Win32 environment block (`KEY=VALUE\0KEY=VALUE\0\0`).
///
/// # Safety
/// `block` must point at a doubly-NUL-terminated UTF-16 environment
/// block.
fn parse_environment_block(block: *const u16) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if block.is_null() {
        return out;
    }
    let mut cursor = block;
    loop {
        let entry = unsafe { from_wide_nul(cursor) };
        if entry.is_empty() {
            break;
        }
        // `=C:=C:\path` drive-current-directory entries start with '=';
        // keep them verbatim so the child sees the same per-drive cwds.
        if let Some((key, value)) = entry[1..].split_once('=') {
            let key = format!("{}{}", &entry[..1], key);
            out.push((key, value.to_string()));
        }
        cursor = unsafe { cursor.add(entry.encode_utf16().count() + 1) };
    }
    out
}

/// Render `KEY=VALUE` pairs as a Win32 environment block.
fn render_environment_block(entries: &[(String, String)]) -> Vec<u16> {
    let mut block: Vec<u16> = Vec::new();
    for (key, value) in entries {
        block.extend(format!("{key}={value}").encode_utf16());
        block.push(0);
    }
    // An empty block still needs its terminating NUL pair.
    block.push(0);
    block
}

/// Render an argv vector as a `CommandLineToArgvW`-compatible command
/// line.
///
/// Reuses M12's [`quote_arg`] so the wrapper quotes exactly the way the
/// service's `ImagePath` does — one quoting implementation, one set of
/// tests.
pub fn render_command_line(command: &[String]) -> String {
    command.iter().map(|arg| quote_arg(arg)).collect::<Vec<_>>().join(" ")
}

/// Build the argv that runs `command` through this wrapper.
///
/// Kept next to the wrapper rather than at the call site so the flag
/// names have exactly one definition, mirroring
/// `in_vm_local_services::drop_privs_exec_command_args` on Unix.
pub fn run_as_user_command_args(
    ah_bin: &Path,
    user: &str,
    identity_source: &str,
    cwd: Option<&Path>,
    workspace: Option<&Path>,
) -> Vec<String> {
    let mut args = vec![
        ah_bin.display().to_string(),
        "--log-file".to_string(),
        "NUL".to_string(),
        "server".to_string(),
        "run-as-user".to_string(),
        "--user".to_string(),
        user.to_string(),
        "--identity-source".to_string(),
        identity_source.to_string(),
    ];
    if let Some(cwd) = cwd {
        args.push("--cwd".to_string());
        args.push(cwd.display().to_string());
    }
    if let Some(workspace) = workspace {
        args.push("--workspace".to_string());
        args.push(workspace.display().to_string());
    }
    args.push("--".to_string());
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn domain_qualified_names_match_bare_ones() {
        assert!(same_account(r"CONTOSO\alice", "alice"));
        assert!(same_account("alice", r"CONTOSO\Alice"));
        assert!(same_account("ALICE", "alice"));
        assert!(!same_account("alice", "bob"));
        assert_eq!(bare_account_name(r"CONTOSO\alice"), "alice");
        assert_eq!(bare_account_name("alice"), "alice");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn environment_block_round_trips() {
        let entries = vec![
            ("USERPROFILE".to_string(), r"C:\Users\alice".to_string()),
            ("PATH".to_string(), r"C:\Windows".to_string()),
        ];
        let block = render_environment_block(&entries);
        let parsed = parse_environment_block(block.as_ptr());
        assert_eq!(parsed, entries);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_empty_environment_block_is_still_terminated() {
        let block = render_environment_block(&[]);
        assert_eq!(block, vec![0u16]);
        assert!(parse_environment_block(block.as_ptr()).is_empty());
    }

    /// The caller's `--env` entries must win over the user's own block,
    /// and must replace case-insensitively (Windows env var names are
    /// case-insensitive, so a merged `Path` and `PATH` would be a bug).
    #[test]
    #[serial_test::parallel(env)]
    fn caller_env_overrides_replace_case_insensitively() {
        let mut entries = vec![
            ("Path".to_string(), r"C:\Windows".to_string()),
            ("USERPROFILE".to_string(), r"C:\Users\alice".to_string()),
        ];
        upsert_env(&mut entries, "PATH", r"C:\agent");
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().any(|(k, v)| k == "PATH" && v == r"C:\agent"));
        assert!(entries.iter().any(|(k, _)| k == "USERPROFILE"));
    }

    /// The exclusion list is the load-bearing half of "agent state lands
    /// in the user's home": these are the variables the *service
    /// account's* environment would otherwise contribute, sending
    /// `~/.claude` and friends to
    /// `C:\Windows\System32\config\systemprofile`. Everything else the
    /// wrapper inherited is per-session context the recorder deliberately
    /// set — the MITM proxy endpoints above all — and dropping it would
    /// silently disconnect the agent from its mocked provider.
    #[test]
    #[serial_test::parallel(env)]
    fn only_home_and_identity_variables_come_from_the_profile() {
        for owned in [
            "USERPROFILE",
            "userprofile",
            "APPDATA",
            "LOCALAPPDATA",
            "HOMEDRIVE",
            "HOMEPATH",
            "TEMP",
            "TMP",
            "USERNAME",
            "USERDOMAIN",
            "HOME",
        ] {
            assert!(
                is_profile_owned_var(owned),
                "{owned} must come from the target user's profile, not the service account's"
            );
        }
        for inherited in [
            "PATH",
            "ANTHROPIC_BASE_URL",
            "OPENAI_API_BASE",
            "AH_CMDTRACE_SOCKET",
            "PWD",
            "SYSTEMROOT",
        ] {
            assert!(
                !is_profile_owned_var(inherited),
                "{inherited} is recorder/session context and must reach the agent"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn command_line_quoting_matches_the_service_image_path_rules() {
        assert_eq!(
            render_command_line(&["claude".into(), "--print".into()]),
            "claude --print"
        );
        assert_eq!(
            render_command_line(&[r"C:\Program Files\ah\ah.exe".into(), "a b".into()]),
            r#""C:\Program Files\ah\ah.exe" "a b""#
        );
    }

    /// The wrapper argv must end with `--` so `trailing_var_arg` picks
    /// up the agent's own flags rather than clap eating them.
    #[test]
    #[serial_test::parallel(env)]
    fn wrapper_argv_ends_with_the_trailing_separator() {
        let args = run_as_user_command_args(
            Path::new(r"C:\ah\ah.exe"),
            r"CONTOSO\alice",
            "configured",
            Some(Path::new(r"C:\ws")),
            Some(Path::new(r"C:\ws")),
        );
        assert_eq!(args.last().map(String::as_str), Some("--"));
        assert!(args.contains(&"run-as-user".to_string()));
        assert!(args.contains(&r"CONTOSO\alice".to_string()));
        assert!(args.contains(&"--workspace".to_string()));
        // The wrapper must not create a log file in the agent home.
        let log_index = args.iter().position(|a| a == "--log-file").expect("--log-file");
        assert_eq!(args[log_index + 1], "NUL");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn wrapper_argv_omits_optional_paths_when_absent() {
        let args = run_as_user_command_args(
            Path::new(r"C:\ah\ah.exe"),
            "alice",
            "configured",
            None,
            None,
        );
        assert!(!args.contains(&"--cwd".to_string()));
        assert!(!args.contains(&"--workspace".to_string()));
        assert_eq!(args.last().map(String::as_str), Some("--"));
    }

    /// The wrapper parses its own argv the way the recorder builds it.
    #[test]
    #[serial_test::parallel(env)]
    fn wrapper_argv_parses_back_through_clap() {
        use clap::Parser;

        #[derive(Parser)]
        struct Harness {
            #[command(flatten)]
            args: RunAsUserArgs,
        }

        let mut argv = vec!["run-as-user".to_string()];
        argv.extend(
            run_as_user_command_args(
                Path::new(r"C:\ah\ah.exe"),
                "alice",
                "inferred-from-workspace",
                Some(Path::new(r"C:\ws")),
                Some(Path::new(r"C:\ws")),
            )
            .into_iter()
            // Drop the leading `ah.exe --log-file NUL server run-as-user`
            // prefix; this harness parses only the wrapper's own flags.
            .skip(5),
        );
        argv.push("claude".to_string());
        argv.push("--print".to_string());
        let parsed = Harness::parse_from(&argv);
        assert_eq!(parsed.args.user, "alice");
        assert_eq!(parsed.args.identity_source, "inferred-from-workspace");
        assert_eq!(parsed.args.cwd.as_deref(), Some(Path::new(r"C:\ws")));
        assert_eq!(parsed.args.workspace.as_deref(), Some(Path::new(r"C:\ws")));
        assert_eq!(parsed.args.command, vec!["claude", "--print"]);
    }

    /// The workspace-owner probe must answer for a path this test
    /// creates — it is the production input to identity source 3, so a
    /// silent `None` would turn every remote request into a refusal.
    #[test]
    #[serial_test::parallel(env)]
    fn workspace_owner_resolves_for_a_path_this_process_created() {
        let dir = tempfile::tempdir().expect("tempdir");
        let owner = path_owner_account(dir.path());
        assert!(
            owner.is_some(),
            "GetNamedSecurityInfoW must name the owner of {}",
            dir.path().display()
        );
        let owner = owner.unwrap();
        assert!(!owner.trim().is_empty(), "owner name must not be blank");
    }

    /// `WTSQueryUserToken` needs `SE_TCB_NAME`. A test process never has
    /// it, so this must fail — and it must fail with the message that
    /// tells an operator why, not with a generic error.
    #[test]
    #[serial_test::parallel(env)]
    fn obtaining_a_token_without_se_tcb_name_fails_with_a_useful_message() {
        let Some(me) = active_console_user() else {
            ci_skip_tracker::record_skipped_test(
                "run_as_user::obtaining_a_token_without_se_tcb_name_fails_with_a_useful_message",
                "no active console session on this host, so there is no logged-on user whose \
                 token the probe could try (and fail) to duplicate",
            );
            return;
        };
        match primary_token_for_user(&me) {
            Ok(_) => panic!(
                "a non-SYSTEM test process must not be able to duplicate '{me}''s token; \
                 if this passes, the process is running with SE_TCB_NAME"
            ),
            Err(reason) => assert!(
                reason.contains("SE_TCB_NAME") || reason.contains("no interactive logon session"),
                "the failure must explain the missing privilege: {reason}"
            ),
        }
    }

    /// A user with no logon session must fail closed, and the message
    /// must say the wrapper is refusing rather than degrading.
    #[test]
    #[serial_test::parallel(env)]
    fn an_unknown_user_fails_closed() {
        let reason = primary_token_for_user("ah-m13-no-such-user-12345")
            .expect_err("a nonexistent user has no logon session");
        assert!(reason.contains("Failing closed"), "{reason}");
        assert!(reason.contains("no stored credential"), "{reason}");
    }
}
