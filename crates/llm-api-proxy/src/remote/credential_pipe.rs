// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The device relay's credential hand-off on Windows (decision Q97,
//! `specs/Remote-LLM-Proxy-Launch.md` § Native Windows devices).
//!
//! On Unix the launcher hands the device token (and the session's credential
//! shim key) to the relay through a pre-filled FIFO
//! ([`super::relay::create_credential_fifo`]). Windows has no FIFO in the
//! filesystem; its counterpart is a **named pipe** that `ah` serves:
//!
//! - its name is random (`\\.\pipe\agent-harbor-relay-credential-<32 hex
//!   digits>`, a version 4 UUID: 122 random bits) and is the only thing the relay's argv carries
//!   (`--remote-proxy-credential-fifo`), as the FIFO's path is on Unix. The
//!   token is never in an argument, the environment or a file;
//! - it is created with `FILE_FLAG_FIRST_PIPE_INSTANCE` (a squatter that
//!   created the name first fails the launch instead of receiving the
//!   token), `PIPE_REJECT_REMOTE_CLIENTS`, a single instance (a second client
//!   is refused with `ERROR_PIPE_BUSY` while the first is connected, and the
//!   pipe is gone once it has been served), and a protected DACL that grants
//!   access to this user's SID alone, which is also its owner
//!   ([`owner_only_sddl`]): the analogue of the FIFO's `0600` in a `0700`
//!   directory;
//! - the relay opens it read-only with `SECURITY_IDENTIFICATION` quality of
//!   service (a server cannot impersonate it), checks that the pipe is owned
//!   by its own user and grants nobody else access ([`check_owner_only_sddl`],
//!   the analogue of the FIFO's owner and mode checks), reads one JSON line
//!   ([`super::relay::credential_payload_line`], the FIFO's bytes) and closes
//!   it before the agent starts.
//!
//! **Why not an inherited handle.** `std::process::Command` on Windows starts
//! every child with `bInheritHandles = TRUE` and has no stable way to pass
//! `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`, so an inheritable pipe handle would
//! reach every process `ah` starts while it exists, and the relay would have
//! to un-inherit it before starting the agent. The relay is also started
//! through more than one substrate (`tokio::process` without a sandbox, the
//! Windows job-object launcher `ah_sandbox_windows::run_in_job_object_with_dlls`
//! with the sandbox), each of which would need a handle list of its own. A
//! name in argv survives every substrate unchanged, exactly as the FIFO's
//! path does on Unix, and no handle of the pipe is ever inheritable
//! (`bInheritHandle = FALSE` on both ends).
//!
//! The platform-neutral parts (the name, the security descriptor's SDDL and
//! its check) are compiled and tested everywhere; the pipe itself is
//! `#[cfg(windows)]`.

use super::relay::RelayError;

/// The prefix of every credential pipe's name. The local-machine form
/// `\\.\pipe\` only: a remote `\\server\pipe\` name is refused.
pub const CREDENTIAL_PIPE_PREFIX: &str = r"\\.\pipe\agent-harbor-relay-credential-";

/// The number of lowercase hex digits after [`CREDENTIAL_PIPE_PREFIX`]: a
/// version 4 UUID in its simple form, of which 122 bits are random (the
/// other 6 are its version and variant).
const CREDENTIAL_PIPE_NONCE_DIGITS: usize = 32;

/// How long `ah` keeps a credential pipe open for its relay to connect. The
/// relay connects as it starts, right after `ah` spawns it; a pipe nobody
/// connected to in this time is closed, and a relay started later fails its
/// launch (no credential), never the reverse.
pub const CREDENTIAL_PIPE_CONNECT_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(300);

/// A fresh credential pipe name: [`CREDENTIAL_PIPE_PREFIX`] and a random
/// version 4 UUID (122 random bits) as 32 lowercase hex digits.
pub fn new_credential_pipe_name() -> String {
    format!("{CREDENTIAL_PIPE_PREFIX}{}", uuid::Uuid::new_v4().simple())
}

/// Refuse anything but a name [`new_credential_pipe_name`] could have made,
/// so the relay is never pointed at another pipe, a remote one or a file.
pub fn validate_credential_pipe_name(name: &str) -> Result<(), RelayError> {
    let nonce_ok = name.strip_prefix(CREDENTIAL_PIPE_PREFIX).is_some_and(|nonce| {
        nonce.len() == CREDENTIAL_PIPE_NONCE_DIGITS
            && nonce.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    });
    if nonce_ok {
        Ok(())
    } else {
        Err(RelayError::Credential(format!(
            "{name:?} is not a credential pipe name ({CREDENTIAL_PIPE_PREFIX} and \
             {CREDENTIAL_PIPE_NONCE_DIGITS} lowercase hex digits)"
        )))
    }
}

/// Whether `sid` is a string SID (`S-1-` and dash-separated decimal
/// numbers), the only form [`owner_only_sddl`] embeds.
fn is_string_sid(sid: &str) -> bool {
    sid.strip_prefix("S-1-").is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .split('-')
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
    })
}

/// The credential pipe's security descriptor, in SDDL
/// (<https://learn.microsoft.com/en-us/windows/win32/secauthz/security-descriptor-string-format>):
/// owned by `user_sid`, with a protected DACL (`P`: nothing inherited) whose
/// one entry allows `user_sid` all access (`GA`). No other principal, the
/// Administrators group and `SYSTEM` included, is granted anything.
pub fn owner_only_sddl(user_sid: &str) -> Result<String, RelayError> {
    if !is_string_sid(user_sid) {
        return Err(RelayError::Invalid(format!(
            "{user_sid:?} is not a string SID"
        )));
    }
    Ok(format!("O:{user_sid}D:P(A;;GA;;;{user_sid})"))
}

/// The top-level components of an SDDL string (`O:`, `G:`, `D:`, `S:`),
/// each with its text. Parentheses (the access entries) are never split.
fn sddl_components(sddl: &str) -> Result<Vec<(char, &str)>, String> {
    let bytes = sddl.as_bytes();
    let mut starts = Vec::new();
    let mut depth = 0_usize;
    for (index, byte) in bytes.iter().enumerate() {
        match byte {
            b'(' => depth += 1,
            b')' => {
                depth = depth.checked_sub(1).ok_or("unbalanced parentheses")?;
            }
            b'O' | b'G' | b'D' | b'S' if depth == 0 && bytes.get(index + 1) == Some(&b':') => {
                starts.push(index);
            }
            _ => {}
        }
    }
    if depth != 0 {
        return Err("unbalanced parentheses".to_string());
    }
    if starts.first() != Some(&0) {
        return Err("does not start with a component".to_string());
    }
    let mut components = Vec::new();
    for (position, start) in starts.iter().enumerate() {
        let end = starts.get(position + 1).copied().unwrap_or(sddl.len());
        components.push((char::from(bytes[*start]), &sddl[start + 2..end]));
    }
    Ok(components)
}

/// Check that `sddl`, a credential pipe's security descriptor as Windows
/// reports it (owner and DACL), is owner-only for `user_sid`: owned by it,
/// with a protected DACL of one or more entries, every one of them an
/// allow entry for `user_sid` (Windows reports the generic right of
/// [`owner_only_sddl`] mapped to the pipe's specific rights, so the rights
/// are not compared). A NULL DACL (`NO_ACCESS_CONTROL`), an empty one, an
/// entry for anyone else, a deny or conditional entry, or another owner is
/// refused, with the reason.
///
/// SIDs are compared as written; [`check_owner_only_sddl_with`] first
/// rewrites each one, which Windows needs because SDDL may spell a SID by an
/// alias (`LA` for the built-in Administrator account).
pub fn check_owner_only_sddl(sddl: &str, user_sid: &str) -> Result<(), String> {
    check_owner_only_sddl_with(sddl, user_sid, &|sid| Some(sid.to_string()))
}

/// [`check_owner_only_sddl`], with every SID of `sddl` first rewritten to
/// its canonical string form by `canonical_sid` (`None`: not a SID, which is
/// refused).
pub fn check_owner_only_sddl_with(
    sddl: &str,
    user_sid: &str,
    canonical_sid: &dyn Fn(&str) -> Option<String>,
) -> Result<(), String> {
    if !is_string_sid(user_sid) {
        return Err(format!("{user_sid:?} is not a string SID"));
    }
    let is_user = |sid: &str| {
        canonical_sid(sid).is_some_and(|canonical| canonical.eq_ignore_ascii_case(user_sid))
    };
    let components = sddl_components(sddl)?;
    let component = |tag: char| {
        let mut found = components.iter().filter(|(found, _)| *found == tag);
        match (found.next(), found.next()) {
            (Some((_, text)), None) => Ok(Some(*text)),
            (None, _) => Ok(None),
            (Some(_), Some(_)) => Err(format!("has more than one {tag}: component")),
        }
    };
    let owner = component('O')?.ok_or("names no owner")?;
    if !is_user(owner) {
        return Err(format!(
            "is owned by {owner}, not by this user ({user_sid})"
        ));
    }
    let dacl = component('D')?.ok_or("has no DACL")?;
    let (flags, entries) = dacl.split_at(dacl.find('(').unwrap_or(dacl.len()));
    if flags.contains("NO_ACCESS_CONTROL") || !flags.contains('P') {
        return Err(format!(
            "has a DACL that is not protected and owner-only (flags {flags:?})"
        ));
    }
    if entries.is_empty() {
        return Err("has an empty DACL".to_string());
    }
    let mut rest = entries;
    while !rest.is_empty() {
        let entry = rest
            .strip_prefix('(')
            .and_then(|inner| inner.split_once(')'))
            .ok_or_else(|| format!("has a malformed DACL entry list {entries:?}"))?;
        let (ace, tail) = entry;
        rest = tail;
        let fields: Vec<&str> = ace.split(';').collect();
        let [kind, _flags, _rights, object, inherited_object, sid] = fields.as_slice() else {
            return Err(format!("has a DACL entry of an unexpected shape ({ace})"));
        };
        if *kind != "A" || !object.is_empty() || !inherited_object.is_empty() {
            return Err(format!(
                "has a DACL entry that is not a plain allow entry ({ace})"
            ));
        }
        if !is_user(sid) {
            return Err(format!("grants access to {sid}, not only to this user"));
        }
    }
    Ok(())
}

#[cfg(windows)]
pub use windows_impl::{create_credential_pipe, read_credential_pipe};

#[cfg(windows)]
mod windows_impl {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle as _;
    use std::time::Duration;

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::windows::named_pipe::{
        ClientOptions, NamedPipeServer, PipeMode, ServerOptions,
    };
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, HANDLE, LocalFree,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
        ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW,
        GetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT,
    };
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, GetTokenInformation, OWNER_SECURITY_INFORMATION,
        PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows_sys::Win32::Storage::FileSystem::SECURITY_IDENTIFICATION;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use zeroize::Zeroizing;

    use super::super::relay::{
        CREDENTIAL_READ_TIMEOUT, CredentialLine, MAX_CREDENTIAL_BYTES, RelayCredential, RelayError,
        credential_line, credential_payload_line,
    };
    use super::{
        CREDENTIAL_PIPE_CONNECT_TIMEOUT, check_owner_only_sddl_with, new_credential_pipe_name,
        owner_only_sddl, validate_credential_pipe_name,
    };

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

    /// A NUL-terminated wide string's text.
    ///
    /// # Safety
    ///
    /// `text` must be null or point at a NUL-terminated UTF-16 string.
    unsafe fn wide_to_string(text: *const u16) -> Option<String> {
        if text.is_null() {
            return None;
        }
        let mut len = 0;
        // SAFETY: the caller guarantees a NUL terminator.
        while unsafe { *text.add(len) } != 0 {
            len += 1;
        }
        // SAFETY: `len` UTF-16 units precede the terminator.
        let units = unsafe { std::slice::from_raw_parts(text, len) };
        String::from_utf16(units).ok()
    }

    /// This process's user SID, as a string SID.
    pub(super) fn current_user_sid() -> std::io::Result<String> {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: the pseudo-handle of this process; `token` is an out
        // parameter.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let token = OwnedHandle(token);
        let mut needed = 0_u32;
        // SAFETY: the documented size probe (null buffer, zero length).
        unsafe { GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &mut needed) };
        if needed == 0 {
            return Err(std::io::Error::last_os_error());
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
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: the buffer now holds an aligned `TOKEN_USER`, whose SID
        // points into the buffer, which outlives the call.
        unsafe { sid_to_string((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid) }
    }

    /// The string form (`S-1-…`) of the SID at `sid`.
    ///
    /// # Safety
    ///
    /// `sid` must point at a valid SID.
    unsafe fn sid_to_string(sid: PSID) -> std::io::Result<String> {
        let mut text: *mut u16 = std::ptr::null_mut();
        // SAFETY: the caller guarantees `sid`; `text` is an out parameter
        // the system allocates.
        if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let text = LocalMemory(text.cast());
        // SAFETY: a NUL-terminated string the system allocated.
        unsafe { wide_to_string(text.0.cast()) }
            .ok_or_else(|| std::io::Error::other("the SID is not UTF-16 text"))
    }

    /// The canonical string form of a SID as SDDL may spell it (`S-1-…`, or
    /// an alias such as `LA` or `BA`); `None` when it is not a SID.
    pub(super) fn canonical_sid(spelled: &str) -> Option<String> {
        let wide: Vec<u16> = spelled.encode_utf16().chain(std::iter::once(0)).collect();
        let mut sid: PSID = std::ptr::null_mut();
        // SAFETY: `wide` is NUL-terminated; the SID is allocated by the
        // system and freed below.
        if unsafe { ConvertStringSidToSidW(wide.as_ptr(), &mut sid) } == 0 {
            return None;
        }
        let sid = LocalMemory(sid);
        // SAFETY: a valid SID the system just made.
        unsafe { sid_to_string(sid.0) }.ok()
    }

    /// The owner and DACL of the kernel object behind `handle`, as SDDL.
    fn handle_sddl(handle: HANDLE) -> std::io::Result<String> {
        let information = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // `handle` is the relay's own client end, so this reads the
        // descriptor the pipe's creator set on the pipe itself. The client
        // opened it with `GENERIC_READ`, which for a pipe maps to
        // `FILE_GENERIC_READ` and includes `READ_CONTROL`, the right
        // `GetSecurityInfo` needs for the owner and DACL
        // (https://learn.microsoft.com/en-us/windows/win32/api/aclapi/nf-aclapi-getsecurityinfo).
        // SAFETY: `handle` is open; only the descriptor out parameter is
        // asked for, which the system allocates and `LocalMemory` frees.
        let status = unsafe {
            GetSecurityInfo(
                handle,
                SE_KERNEL_OBJECT,
                information,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut descriptor,
            )
        };
        if status != 0 {
            return Err(std::io::Error::from_raw_os_error(status as i32));
        }
        let descriptor = LocalMemory(descriptor);
        let mut text: *mut u16 = std::ptr::null_mut();
        // SAFETY: a valid descriptor; `text` is allocated by the system.
        let ok = unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor.0,
                SDDL_REVISION_1,
                information,
                &mut text,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let text = LocalMemory(text.cast());
        // SAFETY: a NUL-terminated string the system allocated.
        unsafe { wide_to_string(text.0.cast()) }
            .ok_or_else(|| std::io::Error::other("the security descriptor is not UTF-16 text"))
    }

    /// Create the one server instance of the credential pipe `name`, with
    /// the security descriptor `sddl`. Must run inside a Tokio runtime.
    ///
    /// `CreateNamedPipeW`
    /// (<https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-createnamedpipew>):
    /// `FILE_FLAG_FIRST_PIPE_INSTANCE` fails with `ERROR_ACCESS_DENIED` when
    /// the name already exists, so a squatter never receives the payload;
    /// `PIPE_REJECT_REMOTE_CLIENTS` refuses SMB clients; `nMaxInstances = 1`
    /// makes a second client wait for an instance that never comes
    /// (`ERROR_PIPE_BUSY`). The descriptor's owner is this token's user,
    /// which a process may always name as an object's owner.
    pub(super) fn create_server(name: &str, sddl: &str) -> std::io::Result<NamedPipeServer> {
        let wide: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: `wide` is NUL-terminated; the descriptor is allocated by
        // the system and freed below.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let descriptor = LocalMemory(descriptor);
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            // Never inheritable: no process `ah` starts gets this handle.
            bInheritHandle: 0,
        };
        // SAFETY: `attributes` and the descriptor it points at outlive the
        // call.
        unsafe {
            ServerOptions::new()
                .first_pipe_instance(true)
                .reject_remote_clients(true)
                .max_instances(1)
                .pipe_mode(PipeMode::Byte)
                // Inbound access too, only so the server sees the client
                // close (its read returns); no data comes in, because the
                // client opens the pipe read-only.
                .access_inbound(true)
                .access_outbound(true)
                .create_with_security_attributes_raw(
                    name,
                    std::ptr::from_mut(&mut attributes).cast(),
                )
        }
    }

    /// Serve `payload` on a new credential pipe `name` from a thread of its
    /// own, created before this returns (so a failure to create it, a name
    /// already taken among them, fails here). The thread waits up to
    /// `connect_timeout` for one client, writes the payload, waits for the
    /// client to close (or [`CREDENTIAL_READ_TIMEOUT`]), and closes the
    /// pipe. Its result is the join handle's.
    ///
    /// The thread runs a Tokio runtime of its own, so it serves the pipe
    /// even while the caller blocks (the Windows sandbox launcher waits for
    /// the relay synchronously).
    pub(super) fn serve_credential_pipe(
        name: &str,
        payload: Zeroizing<String>,
        connect_timeout: Duration,
    ) -> std::io::Result<std::thread::JoinHandle<std::io::Result<()>>> {
        let sddl = owner_only_sddl(&current_user_sid()?).map_err(std::io::Error::other)?;
        let name = name.to_string();
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<std::io::Result<()>>(1);
        let thread = std::thread::Builder::new().name("relay-credential-pipe".to_string()).spawn(
            move || -> std::io::Result<()> {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_io()
                    .enable_time()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = ready_tx.send(Err(error));
                        return Ok(());
                    }
                };
                runtime.block_on(async move {
                    let mut server = match create_server(&name, &sddl) {
                        Ok(server) => {
                            let _ = ready_tx.send(Ok(()));
                            server
                        }
                        Err(error) => {
                            let _ = ready_tx.send(Err(error));
                            return Ok(());
                        }
                    };
                    match tokio::time::timeout(connect_timeout, server.connect()).await {
                        Ok(connected) => connected?,
                        Err(_) => {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::TimedOut,
                                "no relay connected to the credential pipe",
                            ));
                        }
                    }
                    // Bounded too: the payload fits the pipe's buffer, so the
                    // write completes at once unless something is wrong.
                    // Tokio's named pipe (mio) writes through a buffer of its
                    // own, freed with the pipe but not zeroed.
                    match tokio::time::timeout(
                        CREDENTIAL_READ_TIMEOUT,
                        server.write_all(payload.as_bytes()),
                    )
                    .await
                    {
                        Ok(written) => written?,
                        Err(_) => {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::TimedOut,
                                "the relay did not take the credential",
                            ));
                        }
                    }
                    drop(payload);
                    // Data unread when the server end closes may be lost, so
                    // the pipe stays open until the client closes it (the
                    // read ends with `ERROR_BROKEN_PIPE` or `0`).
                    let mut byte = [0_u8; 1];
                    let _ =
                        tokio::time::timeout(CREDENTIAL_READ_TIMEOUT, server.read(&mut byte)).await;
                    let _ = server.disconnect();
                    Ok(())
                })
            },
        )?;
        ready_rx.recv().map_err(|_| {
            std::io::Error::other("the credential pipe's thread ended before it was ready")
        })??;
        Ok(thread)
    }

    /// The launcher's half of the Windows credential hand-off (decision
    /// Q97): serve the device credential (and the session's credential shim
    /// key) on a new credential pipe and return its name, for the relay's
    /// `--remote-proxy-credential-fifo`. Every value is validated before the
    /// pipe is created. The pipe is served once and closed; it is closed
    /// unread after [`CREDENTIAL_PIPE_CONNECT_TIMEOUT`].
    pub fn create_credential_pipe(
        capture_session_id: &str,
        token: &str,
        shim_key: Option<&ah_credentials::switch_shim::ShimKey>,
    ) -> std::io::Result<String> {
        let payload =
            credential_payload_line(capture_session_id, token, shim_key).map_err(|error| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, error.to_string())
            })?;
        let name = new_credential_pipe_name();
        // Detached: the thread ends once it has served the relay or timed
        // out, and its failure is the relay's (no credential), which fails
        // the launch with its own diagnostic.
        drop(serve_credential_pipe(
            &name,
            payload,
            CREDENTIAL_PIPE_CONNECT_TIMEOUT,
        )?);
        Ok(name)
    }

    /// The relay's half: read the credential from the pipe `name`
    /// ([`create_credential_pipe`]).
    ///
    /// The name must be a credential pipe name; the pipe is opened read-only
    /// with identification-level quality of service, must be owned by this
    /// user and grant no one else access ([`check_owner_only_sddl`]), and
    /// must deliver one JSON line of at most
    /// [`super::super::relay::MAX_CREDENTIAL_BYTES`] within 30 seconds. A
    /// pipe another client holds (`ERROR_PIPE_BUSY`) or that no longer
    /// exists is refused, saying so.
    pub async fn read_credential_pipe(name: &str) -> Result<RelayCredential, RelayError> {
        validate_credential_pipe_name(name)?;
        let refuse = |detail: &str| RelayError::Credential(format!("{name}: {detail}"));
        // Identification-level quality of service, so the pipe's server can
        // identify this client but never impersonate it
        // (`SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION` in `CreateFileW`'s
        // flags; https://learn.microsoft.com/en-us/windows/win32/ipc/impersonating-a-named-pipe-client).
        // Tokio's default is the same; it is spelled out because the relay's
        // security relies on it. Tokio opens the client with no security
        // attributes, so its handle is not inheritable.
        let mut client = ClientOptions::new()
            .read(true)
            .write(false)
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(name)
            .map_err(|error| match error.raw_os_error().map(|code| code as u32) {
                Some(ERROR_PIPE_BUSY) => refuse(
                    "another process is connected to the credential pipe; the credential is not \
                     read twice",
                ),
                Some(ERROR_FILE_NOT_FOUND) => refuse(
                    "the credential pipe does not exist (it was already read, or the launcher \
                     closed it)",
                ),
                _ => refuse(&error.to_string()),
            })?;
        let user_sid = current_user_sid().map_err(|error| refuse(&error.to_string()))?;
        let sddl =
            handle_sddl(client.as_raw_handle()).map_err(|error| refuse(&error.to_string()))?;
        check_owner_only_sddl_with(&sddl, &user_sid, &canonical_sid).map_err(|why| {
            refuse(&format!(
                "must be owned by this user with no access for anyone else: it {why}"
            ))
        })?;

        let deadline = tokio::time::Instant::now() + CREDENTIAL_READ_TIMEOUT;
        // Reserved up front for the longest payload the loop can hold (it
        // stops once more than `MAX_CREDENTIAL_BYTES` arrived, at most one
        // chunk later), so the vector never reallocates and leaves an
        // unzeroed copy of the token behind. Tokio's named pipe (mio) reads
        // through a buffer of its own, which is freed with the pipe but not
        // zeroed; the relay holds the token for its lifetime anyway.
        let mut chunk = Zeroizing::new([0_u8; 512]);
        let mut payload = Zeroizing::new(Vec::with_capacity(MAX_CREDENTIAL_BYTES + chunk.len()));
        loop {
            match credential_line(&payload) {
                CredentialLine::Complete(credential) => return credential,
                CredentialLine::TooLarge => return Err(refuse("the payload is too large")),
                CredentialLine::Incomplete => {}
            }
            match tokio::time::timeout_at(deadline, client.read(&mut chunk[..])).await {
                Err(_) => return Err(refuse("no credential arrived within 30 seconds")),
                Ok(Ok(0)) => {
                    return Err(refuse("the pipe ended before the credential was complete"));
                }
                Ok(Ok(read)) => payload.extend_from_slice(&chunk[..read]),
                Ok(Err(error)) if error.kind() == std::io::ErrorKind::BrokenPipe => {
                    return Err(refuse("the pipe ended before the credential was complete"));
                }
                Ok(Err(error)) => return Err(refuse(&error.to_string())),
            }
        }
    }

    #[cfg(test)]
    mod tests {
        //! Windows only: the real named pipe, served and read in this
        //! process and, for the "another process" checks, by `cmd.exe`.

        use super::*;
        use windows_sys::Win32::Foundation::{GetHandleInformation, HANDLE_FLAG_INHERIT};

        const ID: &str = "0190f1d2-3a4b-7c5d-8e6f-0123456789ab";

        fn payload(token: &str) -> Zeroizing<String> {
            credential_payload_line(ID, token, None).expect("payload")
        }

        fn inheritable(handle: HANDLE) -> bool {
            let mut flags = 0_u32;
            // SAFETY: an open handle; `flags` is an out parameter.
            assert_ne!(unsafe { GetHandleInformation(handle, &mut flags) }, 0);
            flags & HANDLE_FLAG_INHERIT != 0
        }

        #[tokio::test]
        async fn credential_pipe_round_trips_with_the_shim_key_and_is_gone_afterwards() {
            let key = ah_credentials::switch_shim::ShimKey::generate();
            let name = create_credential_pipe(ID, "ahpx_fake", Some(&key)).expect("create");
            validate_credential_pipe_name(&name).expect("a credential pipe name");
            let credential = read_credential_pipe(&name).await.expect("read");
            assert_eq!(credential.capture_session_id(), ID);
            assert!(credential.shim_key().expect("the key").matches(&key));
            // Served once: a second read finds nothing to open.
            let error = read_credential_pipe(&name).await.expect_err("read twice");
            assert!(
                error.to_string().contains("does not exist")
                    || error.to_string().contains("another process"),
                "{error}"
            );
        }

        #[tokio::test]
        async fn a_second_server_instance_is_refused() {
            let name = new_credential_pipe_name();
            let first = serve_credential_pipe(&name, payload("ahpx_fake"), Duration::from_secs(30))
                .expect("first instance");
            // FILE_FLAG_FIRST_PIPE_INSTANCE: a squatter (or a second `ah`)
            // cannot create the name again while it exists.
            assert!(
                serve_credential_pipe(&name, payload("ahpx_other"), Duration::from_secs(30))
                    .is_err(),
                "a second instance of the same name must be refused"
            );
            let credential = read_credential_pipe(&name).await.expect("read");
            assert_eq!(credential.capture_session_id(), ID);
            first.join().expect("thread").expect("served");
        }

        #[tokio::test]
        async fn a_second_client_is_refused_while_the_first_is_connected() {
            let name = new_credential_pipe_name();
            let served =
                serve_credential_pipe(&name, payload("ahpx_fake"), Duration::from_secs(30))
                    .expect("serve");
            let first = ClientOptions::new().read(true).write(false).open(&name).expect("first");
            let error = read_credential_pipe(&name).await.expect_err("second client");
            assert!(error.to_string().contains("another process"), "{error}");
            drop(first);
            served.join().expect("thread").expect("served");
        }

        #[tokio::test]
        async fn neither_end_is_inheritable_and_the_pipe_is_owner_only() {
            let name = new_credential_pipe_name();
            let served =
                serve_credential_pipe(&name, payload("ahpx_fake"), Duration::from_secs(30))
                    .expect("serve");
            let client = ClientOptions::new().read(true).write(false).open(&name).expect("open");
            assert!(
                !inheritable(client.as_raw_handle()),
                "the relay's end must not be inherited by the agent it starts"
            );
            let sddl = handle_sddl(client.as_raw_handle()).expect("sddl");
            check_owner_only_sddl_with(&sddl, &current_user_sid().expect("sid"), &canonical_sid)
                .unwrap_or_else(|why| panic!("{sddl}: {why}"));
            drop(client);
            served.join().expect("thread").expect("served");
            // The server end: a fresh instance's handle.
            let runtime_name = new_credential_pipe_name();
            let server = create_server(
                &runtime_name,
                &owner_only_sddl(&current_user_sid().expect("sid")).expect("sddl"),
            )
            .expect("server");
            assert!(
                !inheritable(server.as_raw_handle()),
                "the server end is not inheritable"
            );
        }

        #[tokio::test]
        async fn another_process_cannot_read_the_credential_once_the_relay_has() {
            use ah_process_output::ReliableOutput;
            let name = create_credential_pipe(ID, "ahpx_fake_secret", None).expect("create");
            read_credential_pipe(&name).await.expect("read");
            // Another process of the same user, after the relay: `cmd /c
            // type` opens the pipe by name like any program would.
            let output = std::process::Command::new("cmd.exe")
                .args(["/d", "/c", "type", &name])
                .reliable_output()
                .expect("cmd.exe");
            assert!(!output.status.success(), "the pipe must be gone");
            assert!(
                !String::from_utf8_lossy(&output.stdout).contains("ahpx_fake_secret"),
                "the token must not reach another process"
            );
        }

        #[tokio::test]
        async fn a_pipe_that_grants_others_access_is_refused() {
            let name = new_credential_pipe_name();
            // A pipe anyone may open (Everyone, `WD`), holding a payload.
            let server = create_server(&name, "D:(A;;GA;;;WD)").expect("server");
            let writer = tokio::spawn(async move {
                server.connect().await.expect("connect");
                let mut server = server;
                let _ = server.write_all(payload("ahpx_fake").as_bytes()).await;
                let mut byte = [0_u8; 1];
                let _ = server.read(&mut byte).await;
            });
            let error = read_credential_pipe(&name).await.expect_err("refused");
            assert!(
                error.to_string().contains("must be owned by this user"),
                "{error}"
            );
            writer.await.expect("writer");
        }

        #[tokio::test]
        async fn a_name_that_is_not_a_credential_pipe_is_refused_before_opening() {
            for name in [
                r"\\.\pipe\something-else",
                r"\\server\pipe\agent-harbor-relay-credential-0123456789abcdef0123456789abcdef",
                r"C:\Windows\Temp\credential",
            ] {
                let error = read_credential_pipe(name).await.expect_err("refused");
                assert!(
                    error.to_string().contains("not a credential pipe name"),
                    "{error}"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    //! Platform-neutral: the name and the security descriptor rules.

    use super::*;

    const SID: &str = "S-1-5-21-1004336348-1177238915-682003330-1001";
    const OTHER: &str = "S-1-5-21-1004336348-1177238915-682003330-1002";

    #[test]
    fn new_names_are_valid_and_unique() {
        let first = new_credential_pipe_name();
        let second = new_credential_pipe_name();
        assert_ne!(first, second);
        validate_credential_pipe_name(&first).expect("valid");
        assert!(first.starts_with(r"\\.\pipe\"), "{first}");
    }

    #[test]
    fn names_that_are_not_credential_pipes_are_refused() {
        let nonce = "0123456789abcdef0123456789abcdef";
        validate_credential_pipe_name(&format!("{CREDENTIAL_PIPE_PREFIX}{nonce}")).expect("valid");
        for name in [
            String::new(),
            r"\\.\pipe\other".to_string(),
            format!("{CREDENTIAL_PIPE_PREFIX}{}", &nonce[1..]),
            format!("{CREDENTIAL_PIPE_PREFIX}{nonce}0"),
            format!("{CREDENTIAL_PIPE_PREFIX}{}", nonce.to_uppercase()),
            format!("{CREDENTIAL_PIPE_PREFIX}{}\\..\\x", &nonce[..28]),
            format!(r"\\server\pipe\agent-harbor-relay-credential-{nonce}"),
            "/tmp/.relay-credential-x/credential".to_string(),
        ] {
            let error = validate_credential_pipe_name(&name).expect_err(&name);
            assert!(
                error.to_string().contains("not a credential pipe name"),
                "{error}"
            );
        }
    }

    #[test]
    fn the_descriptor_is_owner_only_and_passes_its_own_check() {
        let sddl = owner_only_sddl(SID).expect("sddl");
        assert_eq!(sddl, format!("O:{SID}D:P(A;;GA;;;{SID})"));
        check_owner_only_sddl(&sddl, SID).expect("owner-only");
        // As Windows reports it once the generic right is mapped.
        check_owner_only_sddl(&format!("O:{SID}D:P(A;;FA;;;{SID})"), SID).expect("mapped");
        assert!(owner_only_sddl("BA").is_err());
        assert!(owner_only_sddl("S-1-5-21-1)(A;;GA;;;WD").is_err());
        assert!(owner_only_sddl("S-1-").is_err());
    }

    /// Windows may spell the user's SID by an SDDL alias (`LA`, the built-in
    /// Administrator account); the check compares canonical forms, and an
    /// alias for anyone else, or a spelling that is no SID, is still refused.
    #[test]
    fn sids_are_compared_in_their_canonical_form() {
        let canonical = |sid: &str| match sid {
            "LA" => Some(SID.to_string()),
            "BA" => Some("S-1-5-32-544".to_string()),
            sid if sid.starts_with("S-1-") => Some(sid.to_string()),
            _ => None,
        };
        check_owner_only_sddl_with("O:LAD:P(A;;FA;;;LA)", SID, &canonical).expect("aliased");
        check_owner_only_sddl_with(&format!("O:LAD:P(A;;FA;;;{SID})"), SID, &canonical)
            .expect("mixed spellings");
        let error = check_owner_only_sddl_with(
            &format!("O:{SID}D:P(A;;FA;;;LA)(A;;FA;;;BA)"),
            SID,
            &canonical,
        )
        .expect_err("Administrators");
        assert!(error.contains("grants access to BA"), "{error}");
        let error = check_owner_only_sddl_with("O:XXD:P(A;;FA;;;LA)", SID, &canonical)
            .expect_err("not a SID");
        assert!(error.contains("owned by XX"), "{error}");
        // Without canonicalization an alias is not the user.
        assert!(check_owner_only_sddl("O:LAD:P(A;;FA;;;LA)", SID).is_err());
    }

    #[test]
    fn descriptors_that_are_not_owner_only_are_refused() {
        let cases = [
            (format!("O:{OTHER}D:P(A;;FA;;;{SID})"), "owned by"),
            (format!("D:P(A;;FA;;;{SID})"), "no owner"),
            (format!("O:{SID}"), "no DACL"),
            (format!("O:{SID}D:NO_ACCESS_CONTROL"), "not protected"),
            (format!("O:{SID}D:(A;;FA;;;{SID})"), "not protected"),
            (format!("O:{SID}D:P"), "empty DACL"),
            (
                format!("O:{SID}D:P(A;;FA;;;{SID})(A;;FA;;;WD)"),
                "grants access to WD",
            ),
            (
                format!("O:{SID}D:P(A;;FA;;;{SID})(A;;FA;;;SY)"),
                "grants access to SY",
            ),
            (format!("O:{SID}D:P(A;;FA;;;BA)"), "grants access to BA"),
            (format!("O:{SID}D:P(D;;FA;;;{SID})"), "not a plain allow"),
            (
                format!("O:{SID}D:P(XA;;FA;;;{SID};(WIN://x))"),
                "unexpected shape",
            ),
            (format!("O:{SID}D:P(A;;FA;;;{SID}"), "unbalanced"),
            (format!("O:{SID}D:P(A;;FA;;;{SID})junk"), "malformed"),
            (format!("O:{SID}O:{SID}D:P(A;;FA;;;{SID})"), "more than one"),
            (
                format!("O:{SID}D:P(OA;;FA;guid;;{SID})"),
                "not a plain allow",
            ),
        ];
        for (sddl, why) in cases {
            let error = check_owner_only_sddl(&sddl, SID).expect_err(&sddl);
            assert!(error.contains(why), "{sddl}: {error} (expected {why:?})");
        }
    }
}
