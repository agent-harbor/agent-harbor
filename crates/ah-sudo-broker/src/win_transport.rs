// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// This module wraps the Win32 named-pipe / token-SID / handle APIs, all of
// which require `unsafe`. The crate as a whole denies `unsafe_code`; this
// per-module allow keeps the discipline elsewhere while permitting the
// small, well-commented FFI blocks below. Each `unsafe` block still carries
// a SAFETY comment describing the invariant it relies on.
#![allow(unsafe_code)]

//! Named-pipe transport for the per-session sudo broker on Windows.
//!
//! This is the Windows analogue of [`crate::transport`] (the Unix-domain-socket
//! transport). The Windows shims (`sudo.exe` / `runas.exe` stand-ins) connect to
//! a per-session pipe `\\.\pipe\ah-sudo-<session>` and exchange the same
//! [`BrokerRequest`] / [`BrokerResponse`] JSON the POSIX path uses, so the
//! policy engine, approval bus, audit log, and stores are 100% shared.
//!
//! Peer verification mirrors `SO_PEERCRED` / `getpeereid`: the broker reads the
//! connected pipe client's PID via `GetNamedPipeClientProcessId`, opens its
//! process token, queries the token-user SID, and stringifies it. The resulting
//! SID flows into [`PeerIdentity::sid`] and is checked by the cross-platform
//! [`crate::win_peer`] logic — the broker never trusts a self-reported identity.
//!
//! The pure SID-parse / peer-authorization decision logic lives in
//! [`crate::win_peer`] (host-testable on Linux); only the thin token-reading
//! wrappers below are `cfg(windows)`.

use crate::PeerIdentity;

/// Named-pipe prefix for a per-session sudo broker, mirroring
/// `ah-sandbox-supervisor-proto::PIPE_PREFIX` (`\\.\pipe\ah-sandbox-`).
pub const PIPE_PREFIX: &str = r"\\.\pipe\ah-sudo-";

/// Build the full pipe path for a session id.
pub fn pipe_path_for(session_id: &str) -> String {
    format!("{PIPE_PREFIX}{session_id}")
}

#[cfg(windows)]
mod windows_impl {
    use super::*;
    use crate::transport::{BrokerRequest, BrokerResponse};
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
    // `PIPE_ACCESS_DUPLEX` lives on `Win32::Storage::FileSystem` in
    // `windows-sys` 0.60 (it is a `FILE_FLAGS_AND_ATTRIBUTES` constant),
    // not on `Win32::System::Pipes`, even though the pipe-creation API
    // consumes it. Import it from the right module or the compile fails
    // with an unresolved-import error.
    use windows_sys::Win32::Storage::FileSystem::{PIPE_ACCESS_DUPLEX, ReadFile, WriteFile};
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_READMODE_BYTE,
        PIPE_TYPE_BYTE, PIPE_WAIT,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, OpenProcessToken, PROCESS_QUERY_INFORMATION,
    };

    /// Maximum request/response line size (defends against an unbounded peer).
    const MAX_LINE_BYTES: usize = 256 * 1024;

    /// RAII HANDLE wrapper closing on drop.
    pub struct OwnedHandle(HANDLE);

    impl OwnedHandle {
        fn raw(&self) -> HANDLE {
            self.0
        }
    }

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                // SAFETY: handle owned here, closed exactly once.
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    // SAFETY: HANDLE is usable across threads on Windows.
    unsafe impl Send for OwnedHandle {}
    unsafe impl Sync for OwnedHandle {}

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// A connected named-pipe server instance for one client.
    pub struct PipeServer {
        handle: OwnedHandle,
    }

    impl PipeServer {
        /// Create the named-pipe server endpoint for `session_id` and block
        /// until a client connects. Returns the connected [`PipeServer`].
        ///
        /// The pipe is created with `PIPE_ACCESS_DUPLEX` (byte mode, blocking),
        /// the same shape the supervisor uses. A real deployment would also
        /// apply a restrictive `SECURITY_ATTRIBUTES` DACL so only the launching
        /// user can open it; that is the named-pipe analogue of the 0600 socket.
        pub fn create_and_connect(session_id: &str) -> std::io::Result<Self> {
            let path = to_wide(&pipe_path_for(session_id));
            // SAFETY: `path` is a valid NUL-terminated wide string for the call's
            // lifetime; all other args are scalar constants.
            let handle = unsafe {
                CreateNamedPipeW(
                    path.as_ptr(),
                    PIPE_ACCESS_DUPLEX,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                    1, // one instance per connection thread
                    64 * 1024,
                    64 * 1024,
                    0,
                    std::ptr::null(),
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                return Err(std::io::Error::last_os_error());
            }
            let owned = OwnedHandle(handle);

            // SAFETY: `owned.raw()` is the freshly created pipe handle.
            let ok = unsafe { ConnectNamedPipe(owned.raw(), std::ptr::null_mut()) };
            if ok == 0 {
                let err = std::io::Error::last_os_error();
                // A client that connected between Create and Connect yields
                // ERROR_PIPE_CONNECTED, which is success.
                if err.raw_os_error() != Some(ERROR_PIPE_CONNECTED as i32) {
                    return Err(err);
                }
            }
            Ok(Self { handle: owned })
        }

        /// Capture the connected client's verified identity (token SID), the
        /// Windows analogue of `SO_PEERCRED` / `getpeereid`. On any failure the
        /// returned [`PeerIdentity`] is unverified, which the policy engine
        /// denies.
        pub fn peer_identity(&self) -> PeerIdentity {
            match self.client_sid_string() {
                Some(sid) => PeerIdentity {
                    uid: None,
                    gid: None,
                    sid: Some(sid),
                },
                None => PeerIdentity {
                    uid: None,
                    gid: None,
                    sid: None,
                },
            }
        }

        /// Resolve the connected client's token-user SID as a string.
        fn client_sid_string(&self) -> Option<String> {
            let mut pid: u32 = 0;
            // SAFETY: handle is a connected pipe server end; out-param is valid.
            let ok = unsafe { GetNamedPipeClientProcessId(self.handle.raw(), &mut pid) };
            if ok == 0 || pid == 0 {
                return None;
            }

            // SAFETY: scalar args; returns null on failure which we check.
            let proc = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION, 0, pid) };
            if proc.is_null() {
                return None;
            }
            let proc = OwnedHandle(proc);

            let mut token: HANDLE = std::ptr::null_mut();
            // SAFETY: `proc` is a valid process handle; token out-param valid.
            let ok = unsafe { OpenProcessToken(proc.raw(), TOKEN_QUERY, &mut token) };
            if ok == 0 {
                return None;
            }
            let token = OwnedHandle(token);

            token_user_sid_string(token.raw())
        }

        /// Receive one newline-delimited JSON [`BrokerRequest`] from the client.
        pub fn recv_request(&self) -> std::io::Result<BrokerRequest> {
            let line = self.read_line()?;
            serde_json::from_slice::<BrokerRequest>(&line)
                .map_err(|e| std::io::Error::other(format!("invalid request: {e}")))
        }

        /// Send one newline-delimited JSON [`BrokerResponse`] to the client.
        pub fn send_response(&self, resp: &BrokerResponse) -> std::io::Result<()> {
            let mut line = serde_json::to_vec(resp)?;
            line.push(b'\n');
            self.write_all(&line)
        }

        fn read_line(&self) -> std::io::Result<Vec<u8>> {
            let mut collected: Vec<u8> = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let mut read: u32 = 0;
                // SAFETY: handle valid; buf/read valid out-params.
                let ok = unsafe {
                    ReadFile(
                        self.handle.raw(),
                        // `windows-sys` 0.60's `ReadFile` binding takes
                        // `*mut u8`; older versions took `*mut c_void`. Pass
                        // the raw byte pointer directly.
                        buf.as_mut_ptr(),
                        buf.len() as u32,
                        &mut read,
                        std::ptr::null_mut(),
                    )
                };
                if ok == 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if read == 0 {
                    break;
                }
                collected.extend_from_slice(&buf[..read as usize]);
                if collected.len() > MAX_LINE_BYTES {
                    return Err(std::io::Error::other("request too large"));
                }
                if collected.contains(&b'\n') {
                    break;
                }
            }
            let end = collected.iter().position(|&b| b == b'\n').unwrap_or(collected.len());
            collected.truncate(end);
            if collected.is_empty() {
                return Err(std::io::Error::other("empty request"));
            }
            Ok(collected)
        }

        fn write_all(&self, mut data: &[u8]) -> std::io::Result<()> {
            while !data.is_empty() {
                let mut written: u32 = 0;
                // SAFETY: handle valid; data slice valid for the call.
                let ok = unsafe {
                    WriteFile(
                        self.handle.raw(),
                        // See the `ReadFile` note above: `windows-sys` 0.60
                        // takes `*const u8`, not `*const c_void`.
                        data.as_ptr(),
                        data.len() as u32,
                        &mut written,
                        std::ptr::null_mut(),
                    )
                };
                if ok == 0 {
                    return Err(std::io::Error::last_os_error());
                }
                data = &data[written as usize..];
            }
            Ok(())
        }
    }

    /// Read a token's user SID and stringify it via `ConvertSidToStringSidW`.
    fn token_user_sid_string(token: HANDLE) -> Option<String> {
        // First call sizes the buffer.
        let mut needed: u32 = 0;
        // SAFETY: token valid; null buffer with 0 size is the documented
        // size-probe form; `needed` receives the required size.
        let _ =
            unsafe { GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed) };
        if needed == 0 {
            return None;
        }
        let mut buf = vec![0u8; needed as usize];
        // SAFETY: buffer is `needed` bytes; out-param valid.
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buf.as_mut_ptr() as *mut c_void,
                needed,
                &mut needed,
            )
        };
        if ok == 0 {
            return None;
        }
        // SAFETY: buffer holds a TOKEN_USER; we read its SID pointer only.
        let token_user = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
        let sid = token_user.User.Sid;
        if sid.is_null() {
            return None;
        }

        let mut wide: *mut u16 = std::ptr::null_mut();
        // SAFETY: `sid` is a valid SID from the token; on success `wide` points
        // to an LSA-allocated string we must free with LocalFree.
        let ok = unsafe { ConvertSidToStringSidW(sid, &mut wide) };
        if ok == 0 || wide.is_null() {
            return None;
        }
        let s = wide_ptr_to_string(wide);
        // SAFETY: `wide` was allocated by ConvertSidToStringSidW; free once.
        unsafe {
            windows_sys::Win32::Foundation::LocalFree(wide as *mut c_void);
        }
        s
    }

    fn wide_ptr_to_string(ptr: *const u16) -> Option<String> {
        if ptr.is_null() {
            return None;
        }
        let mut len = 0usize;
        // SAFETY: NUL-terminated wide string from the OS.
        unsafe {
            while *ptr.add(len) != 0 {
                len += 1;
            }
        }
        // SAFETY: `ptr`/`len` describe a valid u16 slice.
        let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
        Some(String::from_utf16_lossy(slice))
    }
}

// `OwnedHandle` is an implementation detail — it exists only inside
// `windows_impl` to close pipe/token/process handles on drop and is not
// referenced by any downstream crate, so it is not re-exported.
#[cfg(windows)]
pub use windows_impl::PipeServer;

// ── Non-Windows stubs (so the module type-checks on Linux) ──────────────────

/// On non-Windows hosts the named-pipe transport is unavailable; this stub lets
/// the module compile and keeps [`pipe_path_for`] / [`PIPE_PREFIX`] usable in
/// host tests.
#[cfg(not(windows))]
#[derive(Debug)]
pub struct PipeServer;

#[cfg(not(windows))]
impl PipeServer {
    /// Always fails on non-Windows hosts.
    pub fn create_and_connect(_session_id: &str) -> std::io::Result<Self> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "named-pipe transport is Windows-only",
        ))
    }

    /// On non-Windows hosts there is no peer to capture; returns an unverified
    /// identity (which the policy engine denies).
    pub fn peer_identity(&self) -> PeerIdentity {
        PeerIdentity {
            uid: None,
            gid: None,
            sid: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_path_uses_session_namespaced_prefix() {
        let p = pipe_path_for("sudo-1234");
        assert_eq!(p, r"\\.\pipe\ah-sudo-sudo-1234");
        assert!(p.starts_with(PIPE_PREFIX));
    }
}
