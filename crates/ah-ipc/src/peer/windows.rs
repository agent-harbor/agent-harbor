// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Windows account of a named-pipe client
//! (`specs/Sandbox-Profiles.md` SBP-AREQ7; milestone M9k of the status-row
//! plan; `issues/2026-12-04-on-windows-the-daemon-refuses-every-dashboard-and-viewer-registration-so-no-link-or-intent-reaches-a-viewer.org`).
//!
//! The pipe server asks the kernel which process connected
//! (`GetNamedPipeClientProcessId`), opens it for limited query
//! (`PROCESS_QUERY_LIMITED_INFORMATION`, which a same-user process grants
//! even when it runs at a lower integrity level) and reads its primary token:
//!
//! * the token's user SID against this process's (`TokenUser`, `EqualSid`):
//!   another user's peer is never this user's;
//! * whether it is an AppContainer token (`TokenIsAppContainer`), a restricted
//!   token (`IsTokenRestricted`), or runs below this process's integrity level
//!   (`TokenIntegrityLevel`): each is a sandbox Agent Harbor's Windows
//!   backends can use.
//!
//! A peer that passes all four is attested unsandboxed **by its token**. The
//! default interpose-mode sandbox runs its workload with the user's own token
//! (`specs/Sandboxing/Local-Sandboxing-on-Windows.md`), so the token alone
//! cannot tell such a workload from the user's own processes: the daemon also
//! asks whether the peer is in a job object a launcher claimed
//! ([`WindowsPeer::in_job_named`], the launcher names it
//! `ah-sandbox-<session>`), and treats a member as running under that
//! sandbox's profile.
//!
//! The process handle is kept open for the connection's life, so the pid
//! cannot be handed to another process while the daemon still answers about
//! it.
//!
//! References: `GetNamedPipeClientProcessId`
//! (<https://learn.microsoft.com/windows/win32/api/winbase/nf-winbase-getnamedpipeclientprocessid>),
//! `GetTokenInformation`
//! (<https://learn.microsoft.com/windows/win32/api/securitybaseapi/nf-securitybaseapi-gettokeninformation>),
//! `IsProcessInJob`
//! (<https://learn.microsoft.com/windows/win32/api/jobapi/nf-jobapi-isprocessinjob>).

use std::ffi::c_void;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};

use windows_sys::Win32::Foundation::{FALSE, HANDLE};
use windows_sys::Win32::Security::{
    EqualSid, GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, IsTokenRestricted,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER, TokenIntegrityLevel, TokenIsAppContainer,
    TokenUser,
};
use windows_sys::Win32::System::JobObjects::{IsProcessInJob, OpenJobObjectW};

/// `JOB_OBJECT_QUERY`, the access right to query a job's membership
/// (<https://learn.microsoft.com/windows/win32/procthread/job-object-security-and-access-rights>);
/// `windows-sys` 0.60 does not export it from `JobObjects`.
const JOB_OBJECT_QUERY: u32 = 0x0004;
use windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};

use super::SandboxAttestation;

/// What the token of a named-pipe client says about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TokenFacts {
    /// The token's user is this process's user.
    pub same_user: bool,
    /// An AppContainer token.
    pub app_container: bool,
    /// A restricted token.
    pub restricted: bool,
    /// Its integrity level is below this process's.
    pub lower_integrity: bool,
}

impl TokenFacts {
    /// The attestation these facts support on their own (see the module
    /// documentation for what they cannot see).
    pub(super) fn attestation(self) -> SandboxAttestation {
        if !self.same_user {
            return SandboxAttestation::Sandboxed(
                "the pipe client runs as another user".to_string(),
            );
        }
        if self.app_container {
            return SandboxAttestation::Sandboxed(
                "the pipe client runs in an AppContainer".to_string(),
            );
        }
        if self.restricted {
            return SandboxAttestation::Sandboxed(
                "the pipe client runs with a restricted token".to_string(),
            );
        }
        if self.lower_integrity {
            return SandboxAttestation::Sandboxed(
                "the pipe client runs below this process's integrity level".to_string(),
            );
        }
        SandboxAttestation::Unsandboxed
    }
}

/// A named-pipe client: its pid, an open handle to its process, and what its
/// token said when it connected.
pub(super) struct WindowsPeer {
    pub pid: u32,
    process: OwnedHandle,
    pub facts: TokenFacts,
}

impl WindowsPeer {
    /// The client of the connected pipe instance `pipe`, or `None` when the
    /// kernel names no client or its process or token cannot be opened (the
    /// caller then treats the peer as unknown, which is never attested).
    pub(super) fn of_pipe(pipe: HANDLE) -> Option<Self> {
        let mut pid = 0u32;
        // SAFETY: `pipe` is a connected pipe handle the caller owns for the
        // call; `pid` is a valid out pointer.
        if unsafe { GetNamedPipeClientProcessId(pipe, &mut pid) } == FALSE || pid == 0 {
            return None;
        }
        // SAFETY: plain call; a null return is checked below.
        let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid) };
        if raw.is_null() {
            return None;
        }
        // SAFETY: `raw` is a process handle this function just opened and
        // owns from here on.
        let process = unsafe { OwnedHandle::from_raw_handle(raw) };
        let facts = token_facts(process.as_raw_handle())?;
        Some(Self {
            pid,
            process,
            facts,
        })
    }

    /// Whether the peer's process is in the job object named `name` (a
    /// launcher's `ah-sandbox-<session>`). `None` when no such job exists or
    /// it cannot be opened for query.
    pub(super) fn in_job_named(&self, name: &str) -> Option<bool> {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is NUL-terminated and outlives the call.
        let job = unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, FALSE, wide.as_ptr()) };
        if job.is_null() {
            return None;
        }
        // SAFETY: `job` is a handle this function just opened and owns.
        let job = unsafe { OwnedHandle::from_raw_handle(job) };
        let mut member = FALSE;
        // SAFETY: both handles are open for the call; `member` is a valid out
        // pointer.
        let ok = unsafe {
            IsProcessInJob(
                self.process.as_raw_handle(),
                job.as_raw_handle(),
                &mut member,
            )
        };
        (ok != FALSE).then_some(member != FALSE)
    }
}

/// The facts of the primary token of `process`, against this process's own.
fn token_facts(process: HANDLE) -> Option<TokenFacts> {
    let peer = Token::of(process)?;
    // SAFETY: the pseudo-handle of the current process needs no closing.
    let own = Token::of(unsafe { GetCurrentProcess() })?;
    let peer_user = peer.information(TokenUser)?;
    let own_user = own.information(TokenUser)?;
    // SAFETY: both buffers hold a TOKEN_USER the kernel wrote, whose SID
    // points into the same buffer.
    let same_user = unsafe {
        let peer_user = &*(peer_user.as_ptr() as *const TOKEN_USER);
        let own_user = &*(own_user.as_ptr() as *const TOKEN_USER);
        EqualSid(peer_user.User.Sid, own_user.User.Sid) != FALSE
    };
    let app_container = peer
        .information(TokenIsAppContainer)
        .and_then(|buffer| buffer.get(..4).map(|b| u32::from_ne_bytes([b[0], b[1], b[2], b[3]])))
        .is_some_and(|flag| flag != 0);
    // SAFETY: an open token handle.
    let restricted = unsafe { IsTokenRestricted(peer.handle()) } != FALSE;
    let lower_integrity = match (integrity_rid(&peer), integrity_rid(&own)) {
        (Some(peer), Some(own)) => peer < own,
        // An unreadable level is not evidence of an unsandboxed peer.
        _ => true,
    };
    Some(TokenFacts {
        same_user,
        app_container,
        restricted,
        lower_integrity,
    })
}

/// The integrity level of `token`: the last sub-authority of its mandatory
/// label's SID (`SECURITY_MANDATORY_*_RID`).
fn integrity_rid(token: &Token) -> Option<u32> {
    let buffer = token.information(TokenIntegrityLevel)?;
    // SAFETY: the buffer holds a TOKEN_MANDATORY_LABEL whose SID points into
    // it; the sub-authority index is the count minus one, checked non-zero.
    unsafe {
        let label = &*(buffer.as_ptr() as *const TOKEN_MANDATORY_LABEL);
        let sid = label.Label.Sid;
        let count = *GetSidSubAuthorityCount(sid);
        if count == 0 {
            return None;
        }
        Some(*GetSidSubAuthority(sid, u32::from(count) - 1))
    }
}

/// An open primary token, closed on drop.
struct Token(OwnedHandle);

impl Token {
    fn of(process: HANDLE) -> Option<Self> {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: `process` is an open process handle (or the current
        // process's pseudo-handle); `token` is a valid out pointer.
        if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == FALSE {
            return None;
        }
        // SAFETY: a token handle this function just opened and owns.
        Some(Self(unsafe { OwnedHandle::from_raw_handle(token) }))
    }

    fn handle(&self) -> HANDLE {
        self.0.as_raw_handle()
    }

    /// The `class` information of this token, in a buffer aligned for the
    /// structures it holds (`u64` words). `None` when it cannot be read.
    fn information(&self, class: i32) -> Option<AlignedBuffer> {
        let mut needed = 0u32;
        // SAFETY: a size query with no buffer; it fails with
        // ERROR_INSUFFICIENT_BUFFER and reports the size.
        unsafe { GetTokenInformation(self.handle(), class, std::ptr::null_mut(), 0, &mut needed) };
        if needed == 0 {
            return None;
        }
        let mut buffer = AlignedBuffer::new(needed as usize);
        // SAFETY: the buffer is `needed` bytes long and writable.
        let ok = unsafe {
            GetTokenInformation(
                self.handle(),
                class,
                buffer.as_mut_ptr(),
                needed,
                &mut needed,
            )
        };
        (ok != FALSE).then_some(buffer)
    }
}

/// A byte buffer with `u64` alignment, for the token structures.
struct AlignedBuffer {
    words: Vec<u64>,
    len: usize,
}

impl AlignedBuffer {
    fn new(len: usize) -> Self {
        Self {
            words: vec![0u64; len.div_ceil(8)],
            len,
        }
    }

    fn as_ptr(&self) -> *const u8 {
        self.words.as_ptr().cast()
    }

    fn as_mut_ptr(&mut self) -> *mut c_void {
        self.words.as_mut_ptr().cast()
    }

    fn get(&self, range: std::ops::RangeTo<usize>) -> Option<&[u8]> {
        if range.end > self.len {
            return None;
        }
        // SAFETY: `len` bytes of the word buffer are initialized (zeroed,
        // then written by the kernel).
        unsafe { std::slice::from_raw_parts(self.as_ptr(), self.len) }.get(range)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The attestation follows the token facts: only a same-user token with
    /// no AppContainer, restriction or lower integrity is unsandboxed.
    #[test]
    fn token_facts_decide_the_attestation() {
        let clean = TokenFacts {
            same_user: true,
            app_container: false,
            restricted: false,
            lower_integrity: false,
        };
        assert_eq!(clean.attestation(), SandboxAttestation::Unsandboxed);
        for facts in [
            TokenFacts {
                same_user: false,
                ..clean
            },
            TokenFacts {
                app_container: true,
                ..clean
            },
            TokenFacts {
                restricted: true,
                ..clean
            },
            TokenFacts {
                lower_integrity: true,
                ..clean
            },
        ] {
            assert!(
                matches!(facts.attestation(), SandboxAttestation::Sandboxed(_)),
                "{facts:?}"
            );
        }
    }

    /// This process's own token, read as a peer's would be, is a clean
    /// same-user token (the daemon's own processes are unsandboxed).
    #[test]
    fn this_processs_own_token_is_unsandboxed() {
        // SAFETY: the pseudo-handle of the current process.
        let facts = token_facts(unsafe { GetCurrentProcess() }).expect("own token");
        assert!(facts.same_user);
        assert!(!facts.app_container);
        assert!(!facts.restricted);
        assert!(!facts.lower_integrity);
    }

    /// A named-pipe client in this test is this very process: the server
    /// names its pid and attests it unsandboxed, and a job that does not
    /// exist is not a membership.
    #[tokio::test]
    async fn a_same_user_pipe_client_is_attested_unsandboxed() {
        use std::os::windows::io::AsRawHandle as _;
        use tokio::net::windows::named_pipe::{ClientOptions, ServerOptions};
        let name = format!(r"\\.\pipe\ah-ipc-peer-test-{}", std::process::id());
        let server = ServerOptions::new().first_pipe_instance(true).create(&name).expect("server");
        let _client = ClientOptions::new().open(&name).expect("client");
        server.connect().await.expect("connected");
        let peer = WindowsPeer::of_pipe(server.as_raw_handle()).expect("peer");
        assert_eq!(peer.pid, std::process::id());
        assert_eq!(peer.facts.attestation(), SandboxAttestation::Unsandboxed);
        assert_eq!(peer.in_job_named("ah-sandbox-no-such-session-m9k"), None);
    }
}
