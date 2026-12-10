// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Who is on the other end of an accepted connection, as the kernel recorded
//! it when the peer called `connect(2)` — never what the peer says about
//! itself.
//!
//! A sandboxed process can name any session, present any bytes and write any
//! file its sandbox posture lets it write (a dynamic-posture Linux sandbox
//! leaves `$HOME` writable). What it cannot change is the namespace it runs
//! in. [`PeerProcess::sandbox_attestation`] answers the one question that
//! rests on that: does the peer run outside every sandbox this user's Agent
//! Harbor processes start?
//!
//! * **Linux.** Every Agent Harbor sandbox puts its workload in a new user
//!   *and* PID namespace (`sandbox-core`, `NamespaceConfig { user_ns: true,
//!   pid_ns: true, .. }`), and a process can never leave its PID namespace.
//!   The peer is unsandboxed when it runs as this process's user in this
//!   process's PID namespace: its `NSpid` chain in `/proc/<pid>/status` is as
//!   long as this process's own. The pid comes from `SO_PEERCRED`, which the
//!   kernel translates into this namespace (`0` when the peer is not visible
//!   from it). The `/proc` entry is read through a pidfd taken at accept
//!   (`SO_PEERPIDFD`, Linux ≥ 6.5; `pidfd_open` before that), and the answer
//!   only counts if that pidfd's process is still alive after the read: a
//!   living process's pid cannot have been handed to another one.
//!   `/proc/<pid>/status` is readable even for a non-dumpable peer. A
//!   confinement that creates no PID namespace for the process it runs is not
//!   seen by this check; `sandbox-third-party-profile` is one (its first
//!   process stays in the parent PID namespace), and no launcher uses it.
//! * **macOS.** The peer is unsandboxed when it runs as this user and the
//!   kernel reports no Seatbelt profile for it (`sandbox_check`).
//! * **Windows** and unknown peers: [`SandboxAttestation::Unknown`].
//!
//! The same account answers the converse question for a client:
//! [`PeerProcess::trusted_listener`] — may this process trust the *listener*
//! it connected to? A sandboxed process can bind a socket wherever its
//! sandbox lets it write, including a path an unsandboxed client is about to
//! connect to. For a connected client socket the kernel reports the process
//! that called `listen(2)`.

/// The kernel's account of a connected peer. See the module documentation.
pub struct PeerProcess {
    inner: Inner,
}

enum Inner {
    Unknown,
    #[cfg(unix)]
    Unix {
        uid: u32,
        pid: Option<i32>,
        /// The peer's audit token (`LOCAL_PEERTOKEN`), for the code-signature
        /// check ([`PeerProcess::code_signature_attestation`]).
        #[cfg(target_os = "macos")]
        audit_token: Option<[u32; 8]>,
        #[cfg(target_os = "linux")]
        pidfd: Option<std::os::fd::OwnedFd>,
    },
}

/// Whether a peer runs outside every sandbox. See [`PeerProcess::sandbox_attestation`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxAttestation {
    /// The peer runs as this user, outside every sandbox.
    Unsandboxed,
    /// The peer runs inside a sandbox, or as another user. Carries why.
    Sandboxed(String),
    /// This platform, kernel or connection cannot tell. Carries why.
    Unknown(String),
}

/// Whether this process itself runs inside a sandbox: on macOS, under a
/// Seatbelt profile (`sandbox_check` on its own pid, the same check the peer
/// attestation makes). `Unknown` on other platforms, where no caller needs it.
pub fn this_process_sandbox_attestation() -> SandboxAttestation {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: geteuid cannot fail.
        let uid = unsafe { libc::geteuid() };
        macos::attest(uid, i32::try_from(std::process::id()).ok())
    }
    #[cfg(not(target_os = "macos"))]
    {
        SandboxAttestation::Unknown(
            "this process's own sandbox is attested on macOS only".to_string(),
        )
    }
}

/// Whether a peer is signed like this process. See
/// [`PeerProcess::code_signature_attestation`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeSignatureAttestation {
    /// macOS: the peer is signed by this process's team, or, when this process
    /// is an unsigned developer build, the peer is this very executable.
    SameSigner,
    /// macOS: the peer is signed differently, not at all, or invalidly.
    /// Carries why.
    Mismatch(String),
    /// macOS: the check could not be made. Carries why.
    Unknown(String),
    /// This platform has no code signature to check (Linux, Windows).
    NotApplicable,
}

impl std::fmt::Debug for PeerProcess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.inner {
            Inner::Unknown => f.write_str("PeerProcess(unknown)"),
            #[cfg(unix)]
            Inner::Unix { uid, pid, .. } => {
                f.debug_struct("PeerProcess").field("uid", uid).field("pid", pid).finish()
            }
        }
    }
}

impl PeerProcess {
    /// A peer nothing is known about: a connection that did not come from a
    /// socket (an in-memory pipe), or a platform without peer credentials. It
    /// is never attested as unsandboxed.
    pub fn unknown() -> Self {
        Self {
            inner: Inner::Unknown,
        }
    }

    /// The peer of a connected Unix-domain socket.
    #[cfg(unix)]
    pub fn of_unix_stream(stream: &tokio::net::UnixStream) -> Self {
        use std::os::fd::AsRawFd as _;
        let Ok(cred) = stream.peer_cred() else {
            return Self::unknown();
        };
        #[cfg(target_os = "linux")]
        let pidfd = linux::peer_pidfd(stream.as_raw_fd(), cred.pid());
        #[cfg(target_os = "macos")]
        let audit_token = crate::codesign::macos::peer_audit_token(stream.as_raw_fd());
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let _ = stream.as_raw_fd();
        Self {
            inner: Inner::Unix {
                uid: cred.uid(),
                pid: cred.pid(),
                #[cfg(target_os = "macos")]
                audit_token,
                #[cfg(target_os = "linux")]
                pidfd,
            },
        }
    }

    /// The peer of a connected Unix-domain socket named by its descriptor.
    ///
    /// The same account as [`Self::of_unix_stream`], for the endpoints that
    /// are built on `std::os::unix::net::UnixStream` and a thread rather
    /// than on Tokio — `ah_background_proc::control` is one. The credentials
    /// are read from the kernel exactly as Tokio reads them, because
    /// `std`'s own `peer_cred` is still unstable.
    ///
    /// `fd` must be a connected socket this process owns for the duration of
    /// the call; nothing is taken over, and the descriptor stays the
    /// caller's.
    #[cfg(unix)]
    pub fn of_unix_fd(fd: std::os::fd::RawFd) -> Self {
        let Some((uid, pid)) = unix_peer_credentials(fd) else {
            return Self::unknown();
        };
        #[cfg(target_os = "linux")]
        let pidfd = linux::peer_pidfd(fd, pid);
        #[cfg(target_os = "macos")]
        let audit_token = crate::codesign::macos::peer_audit_token(fd);
        Self {
            inner: Inner::Unix {
                uid,
                pid,
                #[cfg(target_os = "macos")]
                audit_token,
                #[cfg(target_os = "linux")]
                pidfd,
            },
        }
    }

    /// Whether the peer is signed like this process (SDS5). On macOS this is
    /// the audit-token code-signature check of [`crate::codesign`]; Linux and
    /// Windows have no code signature to check and answer
    /// [`CodeSignatureAttestation::NotApplicable`], leaving the sandbox
    /// attestation as the check that applies there.
    pub fn code_signature_attestation(&self) -> CodeSignatureAttestation {
        match &self.inner {
            Inner::Unknown => {
                if cfg!(target_os = "macos") {
                    CodeSignatureAttestation::Unknown(
                        "the connection carries no kernel peer credentials".to_string(),
                    )
                } else {
                    CodeSignatureAttestation::NotApplicable
                }
            }
            #[cfg(target_os = "macos")]
            Inner::Unix { audit_token, .. } => crate::codesign::macos::attest(audit_token.as_ref()),
            #[cfg(all(unix, not(target_os = "macos")))]
            Inner::Unix { .. } => CodeSignatureAttestation::NotApplicable,
        }
    }

    /// The effective user id of this process. A peer whose reported uid is
    /// not this one is another user's, whatever the socket's mode says.
    pub fn effective_uid() -> u32 {
        #[cfg(unix)]
        {
            // SAFETY: geteuid cannot fail.
            unsafe { libc::geteuid() }
        }
        #[cfg(not(unix))]
        {
            // No Unix uid exists here; `uid()` is `None` for every peer on
            // these platforms, so no peer can match this value.
            u32::MAX
        }
    }

    /// The user id the kernel reports for the peer, when it reports one.
    ///
    /// GA7's desktop authorization refuses a peer whose uid is not this
    /// process's own, and a peer with no uid at all.
    pub fn uid(&self) -> Option<u32> {
        match &self.inner {
            Inner::Unknown => None,
            #[cfg(unix)]
            Inner::Unix { uid, .. } => Some(*uid),
        }
    }

    /// The peer's process id in this process's PID namespace, when known.
    pub fn pid(&self) -> Option<i32> {
        match &self.inner {
            Inner::Unknown => None,
            #[cfg(unix)]
            Inner::Unix { pid, .. } => *pid,
        }
    }

    /// Whether the listener this process connected to runs as this process's
    /// user: the peer-uid check every client of an Agent Harbor endpoint runs
    /// before it sends anything, so another account that created the socket
    /// where this user's clients connect (a shared directory such as `/tmp`)
    /// receives nothing. The uid is the kernel's (`SO_PEERCRED` on Linux,
    /// `getpeereid` elsewhere; [`Self::of_unix_stream`]). `Err`, with the
    /// reason, for another uid and for a peer the kernel did not describe.
    ///
    /// On Windows no pipe peer is described here: a pipe client checks the
    /// server's user with [`crate::pipe_security::verify_pipe_server`]
    /// ([`crate::connect_same_user`]).
    pub fn check_same_user(&self) -> Result<(), String> {
        self.check_same_user_as(Self::effective_uid())
    }

    /// [`Self::check_same_user`] against the uid `own_uid`.
    // Only a Unix peer has a uid to compare; elsewhere every peer is unknown.
    #[cfg_attr(not(unix), allow(unused_variables))]
    pub(crate) fn check_same_user_as(&self, own_uid: u32) -> Result<(), String> {
        match &self.inner {
            Inner::Unknown => Err("the connection carries no kernel peer credentials".to_string()),
            #[cfg(unix)]
            Inner::Unix { uid, .. } if *uid == own_uid => Ok(()),
            #[cfg(unix)]
            Inner::Unix { uid, .. } => Err(format!(
                "the listener runs as uid {uid}, not as this process's uid {own_uid}"
            )),
        }
    }

    /// Whether this process may trust the peer as the listener it connected
    /// to: `Err` (with the reason) when the listener runs as another user
    /// ([`Self::check_same_user`]) or inside a sandbox nested below this
    /// process.
    ///
    /// On Linux a listener whose pid this PID namespace cannot see runs in an
    /// enclosing PID namespace (every process in a nested one is visible from
    /// here), so it is not inside a sandbox below this process: that is the
    /// case of a sandboxed client reaching the daemon that runs its sandbox.
    /// A visible listener must pass [`Self::sandbox_attestation`]. macOS
    /// requires an unsandboxed listener. Windows describes no pipe peer here
    /// (see `issues/2026-10-13-windows-cannot-attest-a-recorder-control-peer.org`)
    /// and accepts: [`crate::connect_trusted`] checks a pipe server's user
    /// itself there ([`crate::pipe_security::verify_pipe_server`]). Elsewhere
    /// a listener the kernel did not describe is refused.
    pub fn trusted_listener(&self) -> Result<(), String> {
        match &self.inner {
            #[cfg(windows)]
            Inner::Unknown => Ok(()),
            #[cfg(not(windows))]
            Inner::Unknown => Err("the connection carries no kernel peer credentials".to_string()),
            #[cfg(target_os = "linux")]
            Inner::Unix { uid, pid, pidfd } => {
                self.check_same_user()?;
                if pid.is_none_or(|pid| pid <= 0) {
                    return Ok(());
                }
                match linux::attest(*uid, *pid, pidfd.as_ref()) {
                    SandboxAttestation::Unsandboxed => Ok(()),
                    SandboxAttestation::Sandboxed(reason) | SandboxAttestation::Unknown(reason) => {
                        Err(reason)
                    }
                }
            }
            #[cfg(not(target_os = "linux"))]
            #[cfg(unix)]
            Inner::Unix { .. } => {
                self.check_same_user()?;
                match self.sandbox_attestation() {
                    SandboxAttestation::Unsandboxed => Ok(()),
                    SandboxAttestation::Sandboxed(reason) | SandboxAttestation::Unknown(reason) => {
                        Err(reason)
                    }
                }
            }
        }
    }

    /// Whether the peer runs outside every sandbox. See the module
    /// documentation for what that is measured by on each platform.
    pub fn sandbox_attestation(&self) -> SandboxAttestation {
        match &self.inner {
            Inner::Unknown => SandboxAttestation::Unknown(
                "the connection carries no kernel peer credentials".to_string(),
            ),
            #[cfg(target_os = "linux")]
            Inner::Unix { uid, pid, pidfd } => linux::attest(*uid, *pid, pidfd.as_ref()),
            #[cfg(target_os = "macos")]
            Inner::Unix { uid, pid, .. } => macos::attest(*uid, *pid),
            #[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
            Inner::Unix { .. } => SandboxAttestation::Unknown(
                "peer sandbox attestation is not implemented on this platform".to_string(),
            ),
        }
    }
}

/// The connected peer's uid and pid, as the kernel recorded them at
/// `connect(2)`. `None` when the descriptor is not a connected Unix-domain
/// socket, which [`PeerProcess::of_unix_fd`] reads as "nothing is known".
#[cfg(unix)]
fn unix_peer_credentials(fd: std::os::fd::RawFd) -> Option<(u32, Option<i32>)> {
    #[cfg(target_os = "linux")]
    {
        let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
        let mut length = u32::try_from(std::mem::size_of::<libc::ucred>()).ok()?;
        // SAFETY: the buffer is valid for `length` bytes, which the kernel
        // updates to what it wrote.
        let read = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut credentials as *mut libc::ucred).cast(),
                &mut length,
            )
        };
        (read == 0).then_some((credentials.uid, Some(credentials.pid)))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut uid: libc::uid_t = 0;
        let mut gid: libc::gid_t = 0;
        // SAFETY: two valid out-pointers, and a descriptor the caller owns.
        let read = unsafe { libc::getpeereid(fd, &mut uid, &mut gid) };
        if read != 0 {
            return None;
        }
        Some((uid, peer_pid(fd)))
    }
}

/// The connected peer's pid, where the platform reports one beside its uid.
/// macOS has `LOCAL_PEERPID`; elsewhere `getpeereid` gives only credentials,
/// and `None` leaves [`PeerProcess::sandbox_attestation`] to say it cannot
/// tell.
#[cfg(all(unix, not(target_os = "linux")))]
fn peer_pid(fd: std::os::fd::RawFd) -> Option<i32> {
    #[cfg(target_os = "macos")]
    {
        let mut pid: libc::pid_t = 0;
        let mut length = u32::try_from(std::mem::size_of::<libc::pid_t>()).ok()?;
        // SAFETY: a valid out-pointer for `length` bytes, which the kernel
        // updates to what it wrote; `LOCAL_PEERPID` writes one pid_t.
        let read = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                (&mut pid as *mut libc::pid_t).cast(),
                &mut length,
            )
        };
        (read == 0).then_some(pid)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = fd;
        None
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::SandboxAttestation;
    use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};

    /// `SO_PEERPIDFD` (Linux 6.5); not every libc release names it yet.
    const SO_PEERPIDFD: libc::c_int = 77;

    pub(super) fn peer_pidfd(socket: RawFd, pid: Option<i32>) -> Option<OwnedFd> {
        let mut fd: libc::c_int = -1;
        let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: `fd` and `len` are valid for writes of the sizes given.
        let rc = unsafe {
            libc::getsockopt(
                socket,
                libc::SOL_SOCKET,
                SO_PEERPIDFD,
                (&mut fd as *mut libc::c_int).cast(),
                &mut len,
            )
        };
        if rc == 0 && fd >= 0 {
            // SAFETY: the kernel just handed us this descriptor.
            return Some(unsafe { OwnedFd::from_raw_fd(fd) });
        }
        if rc == 0 || !may_fall_back_to_pidfd_open(std::io::Error::last_os_error().raw_os_error()) {
            return None;
        }
        // Older kernels: open one for the pid `SO_PEERCRED` reported. The pid
        // could in principle have been reused in between; `SO_PEERPIDFD`
        // closes that window where it exists.
        let pid = pid.filter(|pid| *pid > 0)?;
        // SAFETY: pidfd_open takes a pid and flags and returns a new fd or -1.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        let fd = RawFd::try_from(fd).ok().filter(|fd| *fd >= 0)?;
        // SAFETY: as above.
        Some(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    /// Whether a failed `SO_PEERPIDFD` may be replaced by `pidfd_open` of the
    /// `SO_PEERCRED` pid: only when the kernel does not know the option
    /// (`ENOPROTOOPT`, before Linux 6.5). Any other failure — on 6.5–6.15 the
    /// peer having exited (`ESRCH`), after which its pid may already name
    /// another process — refuses: the fallback would attest whoever holds the
    /// pid now.
    pub(super) fn may_fall_back_to_pidfd_open(errno: Option<i32>) -> bool {
        errno == Some(libc::ENOPROTOOPT)
    }

    fn pidfd_alive(pidfd: &OwnedFd) -> bool {
        // SAFETY: signal 0 only checks that the process exists.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                pidfd.as_raw_fd(),
                0,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        rc == 0
    }

    /// Length of the `NSpid:` chain in a `/proc/<pid>/status`: how many PID
    /// namespaces, from this `/proc`'s down, the process is nested in.
    fn nspid_depth(status: &str) -> Option<usize> {
        let line = status.lines().find_map(|line| line.strip_prefix("NSpid:"))?;
        let depth = line.split_whitespace().count();
        (depth > 0).then_some(depth)
    }

    pub(super) fn attest(
        uid: u32,
        pid: Option<i32>,
        pidfd: Option<&OwnedFd>,
    ) -> SandboxAttestation {
        // SAFETY: geteuid cannot fail.
        let own_uid = unsafe { libc::geteuid() };
        if uid != own_uid {
            return SandboxAttestation::Sandboxed(format!(
                "the peer runs as uid {uid}, not as this process's uid {own_uid}"
            ));
        }
        let Some(pid) = pid.filter(|pid| *pid > 0) else {
            return SandboxAttestation::Sandboxed(
                "the peer is not visible from this PID namespace".to_string(),
            );
        };
        let Some(pidfd) = pidfd else {
            return SandboxAttestation::Unknown("no pidfd could be taken for the peer".to_string());
        };
        // `/proc` must be this namespace's, or a pid from SO_PEERCRED would
        // name some other process in it.
        // SAFETY: getpid cannot fail.
        let own_pid = unsafe { libc::getpid() };
        let proc_is_ours = std::fs::read_link("/proc/self")
            .ok()
            .and_then(|link| link.to_str()?.parse::<i32>().ok())
            == Some(own_pid);
        if !proc_is_ours {
            return SandboxAttestation::Unknown(
                "/proc is not mounted for this process's PID namespace".to_string(),
            );
        }
        let own = std::fs::read_to_string("/proc/self/status")
            .ok()
            .as_deref()
            .and_then(nspid_depth);
        let peer = std::fs::read_to_string(format!("/proc/{pid}/status"))
            .ok()
            .as_deref()
            .and_then(nspid_depth);
        // What was just read describes the peer only if the peer is still the
        // process holding that pid.
        if !pidfd_alive(pidfd) {
            return SandboxAttestation::Unknown(
                "the peer exited before it could be attested".to_string(),
            );
        }
        match (own, peer) {
            (Some(own), Some(peer)) if own == peer => SandboxAttestation::Unsandboxed,
            (Some(own), Some(peer)) => SandboxAttestation::Sandboxed(format!(
                "the peer runs in a nested PID namespace ({peer} levels deep, this process {own})"
            )),
            _ => SandboxAttestation::Unknown(
                "the PID namespace nesting of the peer could not be read".to_string(),
            ),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::{may_fall_back_to_pidfd_open, nspid_depth};

        /// W1 host review round 3 of 397298971: `SO_PEERPIDFD` failing for
        /// any reason fell back to `pidfd_open` of the `SO_PEERCRED` pid. On
        /// 6.5–6.15 it fails with `ESRCH` once the peer has exited, when that
        /// pid may already be another process's. Only a kernel that does not
        /// know the option falls back.
        #[test]
        fn only_a_kernel_without_so_peerpidfd_falls_back_to_pidfd_open() {
            assert!(may_fall_back_to_pidfd_open(Some(libc::ENOPROTOOPT)));
            for errno in [libc::ESRCH, libc::EINVAL, libc::ENOTCONN, libc::EBADF] {
                assert!(!may_fall_back_to_pidfd_open(Some(errno)), "errno {errno}");
            }
            assert!(!may_fall_back_to_pidfd_open(None));
        }

        #[test]
        fn nspid_depth_counts_the_namespace_chain() {
            assert_eq!(nspid_depth("Name:\tx\nNSpid:\t42\n"), Some(1));
            assert_eq!(nspid_depth("NSpid:\t4242\t1\nNStgid:\t4242\t1\n"), Some(2));
            assert_eq!(nspid_depth("Name:\tx\n"), None);
        }
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::SandboxAttestation;

    unsafe extern "C" {
        /// libsystem_sandbox: non-zero when `pid` runs under a Seatbelt
        /// profile (with a null operation and `SANDBOX_FILTER_NONE`).
        fn sandbox_check(
            pid: libc::pid_t,
            operation: *const libc::c_char,
            filter_type: libc::c_int,
            ...
        ) -> libc::c_int;
    }

    pub(super) fn attest(uid: u32, pid: Option<i32>) -> SandboxAttestation {
        // SAFETY: geteuid cannot fail.
        let own_uid = unsafe { libc::geteuid() };
        if uid != own_uid {
            return SandboxAttestation::Sandboxed(format!(
                "the peer runs as uid {uid}, not as this process's uid {own_uid}"
            ));
        }
        let Some(pid) = pid.filter(|pid| *pid > 0) else {
            return SandboxAttestation::Unknown("the peer's pid is unknown".to_string());
        };
        // SAFETY: a null operation with SANDBOX_FILTER_NONE (0) takes no
        // further arguments.
        let sandboxed = unsafe { sandbox_check(pid, std::ptr::null(), 0) };
        if sandboxed == 0 {
            SandboxAttestation::Unsandboxed
        } else {
            SandboxAttestation::Sandboxed("the peer runs under a Seatbelt profile".to_string())
        }
    }
}

/// Whichever of [`nested_namespace_peer`] and [`seatbelt_peer`] this target
/// has: a process the kernel places inside a sandbox, connected to a socket,
/// for tests of what such a process can and cannot do through it.
///
/// A boundary that has to hold on both platforms is tested through this
/// alias, so one cell proves it on each. Only [`spawn`](seatbelt_peer::spawn)
/// is common: the Linux module's `listen` (a sandboxed process squatting a
/// path a client is about to connect to) has no macOS counterpart yet, and a
/// test that needs it stays Linux-only.
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub use self::nested_namespace_peer as sandboxed_peer;
#[cfg(target_os = "macos")]
#[doc(hidden)]
pub use self::seatbelt_peer as sandboxed_peer;

/// A process inside a new user and PID namespace — the shape of every Agent
/// Harbor Linux sandbox — connected to a socket, for tests of what such a
/// process can and cannot do through it.
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub mod nested_namespace_peer {
    use std::ffi::CString;
    use std::io::{self, Read as _};
    use std::os::fd::{FromRawFd as _, RawFd};
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::Path;

    /// The forked peer. Dropping it kills it.
    pub struct NestedNamespacePeer {
        pub(super) pid: libc::pid_t,
        pub(super) output: Option<std::fs::File>,
    }

    impl NestedNamespacePeer {
        /// Everything the peer read from its connection, until the other end
        /// closed it. Blocking.
        pub fn read_until_closed(&mut self) -> io::Result<Vec<u8>> {
            let mut bytes = Vec::new();
            if let Some(mut output) = self.output.take() {
                output.read_to_end(&mut bytes)?;
            }
            Ok(bytes)
        }

        /// How the peer ended: `0` when it connected and wrote its opener,
        /// non-zero (see [`spawn`]) when it could not.
        pub fn wait(mut self) -> io::Result<i32> {
            self.output.take();
            let mut status = 0;
            // SAFETY: waits for our own child.
            let rc = unsafe { libc::waitpid(self.pid, &mut status, 0) };
            self.pid = 0;
            if rc < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(if libc::WIFEXITED(status) {
                libc::WEXITSTATUS(status)
            } else {
                -1
            })
        }
    }

    impl Drop for NestedNamespacePeer {
        fn drop(&mut self) {
            if self.pid > 0 {
                // SAFETY: our own child; its child dies with it (PDEATHSIG).
                unsafe {
                    libc::kill(self.pid, libc::SIGKILL);
                    libc::waitpid(self.pid, std::ptr::null_mut(), 0);
                }
            }
        }
    }

    /// Exit codes of the peer when a step fails: 10 `unshare`, 11 `fork`,
    /// 12 `socket`, 13 `connect`, 14 `write`.
    ///
    /// Fork a child that enters a new user and PID namespace, and a grandchild
    /// — the new namespace's init — that connects to `socket`, writes
    /// `opener`, and copies everything it then reads into a pipe this process
    /// reads with [`NestedNamespacePeer::read_until_closed`].
    pub fn spawn(socket: &Path, opener: &[u8]) -> io::Result<NestedNamespacePeer> {
        fork_nested(socket, opener, Role::Connect)
    }

    /// Exit codes of the peer when a step fails: 10 `unshare`, 11 `fork`,
    /// 12 `socket`, 15 `bind`, 16 `listen`, 17 `accept`.
    ///
    /// Like [`spawn`], but the grandchild *listens* at `socket` (which must
    /// not exist), accepts one connection, writes `reply` to it and copies
    /// everything the connecting process sends into the pipe
    /// [`NestedNamespacePeer::read_until_closed`] reads: a sandboxed process
    /// squatting the path a client is about to connect to. Returns once the
    /// socket is bound.
    pub fn listen(socket: &Path, reply: &[u8]) -> io::Result<NestedNamespacePeer> {
        let mut peer = fork_nested(socket, reply, Role::Listen)?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !socket.exists() {
            if std::time::Instant::now() > deadline {
                let status = std::mem::replace(&mut peer.pid, 0);
                // SAFETY: our own child.
                unsafe {
                    libc::kill(status, libc::SIGKILL);
                    libc::waitpid(status, std::ptr::null_mut(), 0);
                }
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the nested listener never bound its socket",
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        Ok(peer)
    }

    #[derive(Clone, Copy)]
    pub(super) enum Role {
        Connect,
        Listen,
        /// Listen, as the user `uid`, in this user and PID namespace:
        /// [`super::other_user_peer`].
        ListenAs(libc::uid_t),
    }

    pub(super) fn fork_nested(
        socket: &Path,
        payload: &[u8],
        role: Role,
    ) -> io::Result<NestedNamespacePeer> {
        let path = CString::new(socket.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in socket path"))?;
        // SAFETY: zeroed sockaddr_un is a valid value.
        let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
        let bytes = path.as_bytes_with_nul();
        if bytes.len() > addr.sun_path.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "socket path too long",
            ));
        }
        for (slot, byte) in addr.sun_path.iter_mut().zip(bytes) {
            *slot = *byte as libc::c_char;
        }
        let opener = payload.to_vec();

        let mut pipe: [RawFd; 2] = [-1, -1];
        // SAFETY: `pipe` has room for two fds.
        if unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let [read_end, write_end] = pipe;

        // SAFETY: the child only makes async-signal-safe system calls on data
        // prepared above, then `_exit`s.
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            let error = io::Error::last_os_error();
            // SAFETY: closing our own fds.
            unsafe {
                libc::close(read_end);
                libc::close(write_end);
            }
            return Err(error);
        }
        if pid == 0 {
            // SAFETY: see above.
            unsafe { child(&addr, &opener, role, read_end, write_end) }
        }
        // SAFETY: the parent keeps only the read end.
        unsafe { libc::close(write_end) };
        Ok(NestedNamespacePeer {
            pid,
            // SAFETY: we own `read_end`.
            output: Some(unsafe { std::fs::File::from_raw_fd(read_end) }),
        })
    }

    unsafe fn child(
        addr: &libc::sockaddr_un,
        opener: &[u8],
        role: Role,
        read_end: RawFd,
        write_end: RawFd,
    ) -> ! {
        unsafe {
            libc::close(read_end);
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            if let Role::ListenAs(uid) = role {
                // Another account, in this namespace: drop the supplementary
                // groups, then every gid and uid. Raw system calls, because
                // this child of a multi-threaded process must not take the C
                // library's set*id machinery, which signals threads the child
                // does not have. Each step needs CAP_SETGID or CAP_SETUID.
                if libc::syscall(libc::SYS_setgroups, 0, std::ptr::null::<libc::gid_t>()) != 0 {
                    libc::_exit(20);
                }
                if libc::syscall(libc::SYS_setresgid, uid, uid, uid) != 0 {
                    libc::_exit(21);
                }
                if libc::syscall(libc::SYS_setresuid, uid, uid, uid) != 0 {
                    libc::_exit(22);
                }
            } else {
                if libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWPID) != 0 {
                    libc::_exit(10);
                }
                let inner = libc::fork();
                if inner < 0 {
                    libc::_exit(11);
                }
                if inner > 0 {
                    libc::close(write_end);
                    let mut status = 0;
                    libc::waitpid(inner, &mut status, 0);
                    libc::_exit(if libc::WIFEXITED(status) {
                        libc::WEXITSTATUS(status)
                    } else {
                        1
                    });
                }
                // The new PID namespace's init.
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            }
            let mut fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
            if fd < 0 {
                libc::_exit(12);
            }
            let addr_len = std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t;
            match role {
                Role::Connect => {
                    if libc::connect(fd, (addr as *const libc::sockaddr_un).cast(), addr_len) != 0 {
                        libc::_exit(13);
                    }
                }
                Role::Listen | Role::ListenAs(_) => {
                    if libc::bind(fd, (addr as *const libc::sockaddr_un).cast(), addr_len) != 0 {
                        libc::_exit(15);
                    }
                    if libc::listen(fd, 1) != 0 {
                        libc::_exit(16);
                    }
                    let connection = libc::accept4(
                        fd,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        libc::SOCK_CLOEXEC,
                    );
                    if connection < 0 {
                        libc::_exit(17);
                    }
                    libc::close(fd);
                    fd = connection;
                }
            }
            let mut written = 0;
            while written < opener.len() {
                let n = libc::send(
                    fd,
                    opener[written..].as_ptr().cast(),
                    opener.len() - written,
                    libc::MSG_NOSIGNAL,
                );
                if n <= 0 {
                    if matches!(role, Role::Listen | Role::ListenAs(_)) {
                        // The client hung up; what it sent is still to read.
                        break;
                    }
                    libc::_exit(14);
                }
                written += n as usize;
            }
            let mut buf = [0u8; 4096];
            loop {
                let n = libc::read(fd, buf.as_mut_ptr().cast(), buf.len());
                if n <= 0 {
                    break;
                }
                libc::write(write_end, buf.as_ptr().cast(), n as usize);
            }
            libc::_exit(0);
        }
    }
}

/// A process of another account listening at a socket: an account that
/// created the socket a client of this user is about to connect to (a shared
/// directory such as `/tmp` lets it), for tests of the peer-uid check every
/// client runs before it sends ([`PeerProcess::check_same_user`],
/// [`crate::connect_same_user`]).
///
/// Unlike [`nested_namespace_peer`], the listener stays in this user and PID
/// namespace and differs only by its uid: what the kernel then reports for
/// it (`SO_PEERCRED`) is another uid, and nothing else about it is odd.
/// Taking another uid needs `CAP_SETUID` and `CAP_SETGID` (root);
/// [`listen`](other_user_peer::listen) says so, rather than timing out,
/// without them.
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub mod other_user_peer {
    use std::io;
    use std::path::Path;

    pub use super::nested_namespace_peer::NestedNamespacePeer as OtherUserPeer;
    use super::nested_namespace_peer::{Role, fork_nested};

    /// The uid of the `nobody` account, the other account tests listen as.
    pub const NOBODY: libc::uid_t = 65534;

    /// Exit codes of the listener when a step fails: 20 `setgroups`, 21
    /// `setresgid`, 22 `setresuid`, 12 `socket`, 15 `bind`, 16 `listen`, 17
    /// `accept`.
    ///
    /// Fork a child that becomes the user `uid`, listens at `socket` (which
    /// must not exist, in a directory `uid` may create it in), accepts one
    /// connection, writes `reply` to it and copies everything the connecting
    /// process sends into the pipe
    /// [`OtherUserPeer::read_until_closed`] reads. Returns once the socket is
    /// bound.
    ///
    /// # Errors
    /// The child cannot be forked, or cannot become `uid` or bind
    /// (`PermissionDenied` naming the step), or never binds.
    pub fn listen(socket: &Path, uid: libc::uid_t, reply: &[u8]) -> io::Result<OtherUserPeer> {
        let mut peer = fork_nested(socket, reply, Role::ListenAs(uid))?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !socket.exists() {
            let mut status = 0;
            // SAFETY: polls our own child without blocking.
            let exited = unsafe { libc::waitpid(peer.pid, &mut status, libc::WNOHANG) };
            if exited == peer.pid {
                peer.pid = 0;
                let code = if libc::WIFEXITED(status) {
                    libc::WEXITSTATUS(status)
                } else {
                    -1
                };
                let step = match code {
                    20 => "setgroups",
                    21 => "setresgid",
                    22 => "setresuid",
                    12 => "socket",
                    15 => "bind",
                    16 => "listen",
                    _ => "an unknown step",
                };
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "the listener of uid {uid} failed at {step} (exit {code}); taking \
                         another uid needs root"
                    ),
                ));
            }
            if std::time::Instant::now() > deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the listener of another uid never bound its socket",
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        Ok(peer)
    }
}

/// A process under a macOS Seatbelt profile — the shape of every Agent Harbor
/// macOS sandbox (`ah_sandbox_macos`, which compiles an SBPL profile and
/// applies it with `sandbox_init`) — connected to a socket, for tests of what
/// such a process can and cannot do through it. The Linux counterpart is
/// [`nested_namespace_peer`]; [`sandboxed_peer`] is whichever this target has.
///
/// # The profile is the weakest one there is, on purpose
///
/// `(version 1)(allow default)` permits everything. What
/// [`PeerProcess::sandbox_attestation`] reads on macOS is whether the peer
/// runs under a profile *at all* (`sandbox_check` with a null operation), so a
/// peer confined only by the most permissive profile that exists is the
/// hardest case a gate built on that attestation has to refuse — and a real
/// Agent Harbor profile, which is deny-default, is refused a fortiori. A
/// deny-default profile would also have to be granted the endpoint's socket
/// before it could reach it at all, which would make the cell prove the
/// profile rather than the gate.
///
/// # Why `sandbox-exec` and `nc` rather than `fork` + `sandbox_init`
///
/// The Linux peer forks and calls `unshare`, which allocates nothing. Its
/// macOS analogue would be `fork` then `sandbox_init`, and `sandbox_init`
/// allocates: a `fork` from the multi-threaded process a test runs in can
/// inherit a held allocator lock and deadlock in the child. `posix_spawn`
/// (what [`std::process::Command`] uses) has no such hazard, and
/// `sandbox-exec(1)` is the supported way to put another program under a
/// profile. `nc -U` then makes the connection, so the peer the kernel reports
/// is a process under a Seatbelt profile — which is the whole of what the
/// attestation is about. `nc` being Apple-signed rather than this executable
/// matters only to [`PeerProcess::code_signature_attestation`], a separate
/// check that no sandbox gate consults.
#[cfg(target_os = "macos")]
#[doc(hidden)]
pub mod seatbelt_peer {
    use std::io::{self, Read as _, Write as _};
    use std::path::Path;
    use std::process::{Child, Command, Stdio};

    /// The Seatbelt profile the peer runs under. See the module docs for why
    /// it is the permissive one.
    const PROFILE: &str = "(version 1)(allow default)";

    /// The spawned peer. Dropping it kills it.
    pub struct SeatbeltPeer {
        child: Option<Child>,
    }

    impl SeatbeltPeer {
        /// Everything the peer read from its connection, until the other end
        /// closed it. Blocking.
        pub fn read_until_closed(&mut self) -> io::Result<Vec<u8>> {
            let mut bytes = Vec::new();
            if let Some(stdout) = self.child.as_mut().and_then(|child| child.stdout.take()) {
                let mut stdout = stdout;
                stdout.read_to_end(&mut bytes)?;
            }
            Ok(bytes)
        }

        /// How the peer ended: `0` when it connected and wrote its opener and
        /// the other end then closed, non-zero when it could not connect
        /// (`nc`'s own exit status) or was signalled (`-1`).
        pub fn wait(mut self) -> io::Result<i32> {
            let Some(mut child) = self.child.take() else {
                return Err(io::Error::other("the seatbelt peer was already reaped"));
            };
            drop(child.stdout.take());
            let status = child.wait()?;
            Ok(status.code().unwrap_or(-1))
        }
    }

    impl Drop for SeatbeltPeer {
        fn drop(&mut self) {
            if let Some(mut child) = self.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    /// Spawn a process under a Seatbelt profile that connects to `socket`,
    /// writes `opener`, and copies everything it then reads where
    /// [`SeatbeltPeer::read_until_closed`] can read it.
    ///
    /// The opener is written from a thread, so an opener larger than a pipe
    /// buffer cannot deadlock against an endpoint that answers before reading
    /// all of it.
    pub fn spawn(socket: &Path, opener: &[u8]) -> io::Result<SeatbeltPeer> {
        let mut child = Command::new("/usr/bin/sandbox-exec")
            .args(["-p", PROFILE, "/usr/bin/nc", "-U"])
            .arg(socket)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("the seatbelt peer has no stdin"))?;
        let opener = opener.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&opener);
            let _ = stdin.flush();
        });
        Ok(SeatbeltPeer { child: Some(child) })
    }
}

#[cfg(all(test, target_os = "macos"))]
mod macos_sandbox_attestation_tests {
    use super::*;

    /// The macOS half of `this_process_is_unsandboxed_and_a_nested_pid_namespace_is_not`:
    /// without it, every macOS gate built on [`PeerProcess::sandbox_attestation`]
    /// rests on a function never once observed to say `Sandboxed` on this
    /// platform, and a cell asserting a refusal could pass because the gate
    /// refuses everything.
    #[tokio::test]
    async fn this_process_is_unsandboxed_and_a_seatbelt_peer_is_not() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("peer.sock");
        let listener = tokio::net::UnixListener::bind(&path).expect("bind");

        // A peer outside every profile: this very process.
        let _client = tokio::net::UnixStream::connect(&path).await.expect("connect");
        let (server, _) = listener.accept().await.expect("accept");
        let peer = PeerProcess::of_unix_stream(&server);
        assert_eq!(peer.pid(), Some(std::process::id() as i32));
        assert_eq!(peer.sandbox_attestation(), SandboxAttestation::Unsandboxed);

        // A peer under a Seatbelt profile, as every Agent Harbor macOS
        // sandbox runs its workload.
        let mut confined =
            seatbelt_peer::spawn(&path, b"x").expect("spawn a peer under a Seatbelt profile");
        let (server, _) =
            tokio::time::timeout(std::time::Duration::from_secs(30), listener.accept())
                .await
                .expect("the confined peer connects within 30s")
                .expect("accept the confined peer");
        let peer = PeerProcess::of_unix_stream(&server);
        let attestation = peer.sandbox_attestation();
        assert!(
            matches!(attestation, SandboxAttestation::Sandboxed(_)),
            "a process under a Seatbelt profile must not attest as unsandboxed: {attestation:?}"
        );
        drop(server);
        let _ = confined.read_until_closed();

        assert!(matches!(
            PeerProcess::unknown().sandbox_attestation(),
            SandboxAttestation::Unknown(_)
        ));
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn this_process_is_unsandboxed_and_a_nested_pid_namespace_is_not() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("peer.sock");
        let listener = tokio::net::UnixListener::bind(&path).expect("bind");

        // A peer in this process's own namespaces.
        let _client = tokio::net::UnixStream::connect(&path).await.expect("connect");
        let (server, _) = listener.accept().await.expect("accept");
        let peer = PeerProcess::of_unix_stream(&server);
        assert_eq!(peer.pid(), Some(std::process::id() as i32));
        assert_eq!(peer.sandbox_attestation(), SandboxAttestation::Unsandboxed);

        // A peer in a new user + PID namespace, as every sandbox runs its
        // workload.
        let nested = nested_namespace_peer::spawn(&path, b"x").expect("fork the nested peer");
        let (server, _) = listener.accept().await.expect("accept the nested peer");
        let peer = PeerProcess::of_unix_stream(&server);
        assert!(
            matches!(peer.sandbox_attestation(), SandboxAttestation::Sandboxed(_)),
            "a process in a nested PID namespace must not attest as unsandboxed: {:?}",
            peer.sandbox_attestation()
        );
        drop(server);
        assert_eq!(
            nested.wait().expect("wait"),
            0,
            "the nested peer must have connected"
        );

        assert!(matches!(
            PeerProcess::unknown().sandbox_attestation(),
            SandboxAttestation::Unknown(_)
        ));
    }

    /// A client trusts a listener of its own namespace, and not one a
    /// sandboxed process bound at the path it connects to.
    #[tokio::test]
    async fn a_listener_in_a_nested_pid_namespace_is_not_trusted() {
        let dir = tempfile::tempdir().expect("tempdir");

        let path = dir.path().join("ours.sock");
        let _listener = tokio::net::UnixListener::bind(&path).expect("bind");
        let client = tokio::net::UnixStream::connect(&path).await.expect("connect");
        assert_eq!(
            PeerProcess::of_unix_stream(&client).trusted_listener(),
            Ok(())
        );
        assert!(crate::connect_trusted(&path).await.is_ok());

        let path = dir.path().join("squatted.sock");
        let mut squatter =
            nested_namespace_peer::listen(&path, b"reply").expect("fork the nested listener");
        let error = match crate::connect_trusted(&path).await {
            Ok(_) => panic!("a listener in a nested PID namespace must not be trusted"),
            Err(error) => error,
        };
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::PermissionDenied,
            "{error}"
        );
        assert!(
            error.to_string().contains("nested PID namespace"),
            "{error}"
        );
        let received = tokio::task::spawn_blocking(move || squatter.read_until_closed())
            .await
            .expect("join")
            .expect("read the squatter's capture");
        assert!(received.is_empty(), "nothing reaches the squatter");
    }
}

/// SDS5: the code-signature attestation the control socket applies before it
/// mints a UI credential. These run on macOS CI.
#[cfg(all(test, target_os = "macos"))]
mod macos_code_signature_tests {
    use super::*;

    /// This test binary is an unsigned (linker ad-hoc signed) developer build,
    /// so a peer is accepted only when it is this very executable: a
    /// connection from this process is, `/usr/bin/nc` (Apple-signed, another
    /// executable) is not. The second half is the control that the check can
    /// refuse at all.
    #[tokio::test]
    async fn only_a_peer_signed_like_this_process_is_the_same_signer() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("peer.sock");
        let listener = tokio::net::UnixListener::bind(&path).expect("bind");

        let _client = tokio::net::UnixStream::connect(&path).await.expect("connect");
        let (server, _) = listener.accept().await.expect("accept");
        assert_eq!(
            PeerProcess::of_unix_stream(&server).code_signature_attestation(),
            CodeSignatureAttestation::SameSigner
        );

        let mut nc = std::process::Command::new("/usr/bin/nc")
            .arg("-U")
            .arg(&path)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn /usr/bin/nc");
        let (server, _) =
            tokio::time::timeout(std::time::Duration::from_secs(10), listener.accept())
                .await
                .expect("nc connects within 10s")
                .expect("accept nc");
        let attestation = PeerProcess::of_unix_stream(&server).code_signature_attestation();
        let _ = nc.kill();
        let _ = nc.wait();
        assert!(
            matches!(attestation, CodeSignatureAttestation::Mismatch(_)),
            "another executable must not attest as the same signer: {attestation:?}"
        );

        assert!(matches!(
            PeerProcess::unknown().code_signature_attestation(),
            CodeSignatureAttestation::Unknown(_)
        ));
    }
}

#[cfg(all(test, not(target_os = "macos"), unix))]
mod code_signature_not_applicable_tests {
    use super::*;

    /// Linux has no code signature to check: the attestation says so rather
    /// than claiming a match, and the sandbox attestation stays the check.
    #[tokio::test]
    async fn a_unix_peer_has_no_code_signature_attestation_off_macos() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("peer.sock");
        let listener = tokio::net::UnixListener::bind(&path).expect("bind");
        let _client = tokio::net::UnixStream::connect(&path).await.expect("connect");
        let (server, _) = listener.accept().await.expect("accept");
        assert_eq!(
            PeerProcess::of_unix_stream(&server).code_signature_attestation(),
            CodeSignatureAttestation::NotApplicable
        );
    }
}
