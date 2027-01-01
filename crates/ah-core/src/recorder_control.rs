// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Who may register as a session's PTY recorder.
//!
//! A recorder's control connection
//! ([`crate::task_manager_wire::TaskManagerMessage::RegisterRecorderControl`])
//! is the route a session's interactive input travels down — `ah session
//! prompt`, keystrokes typed into `ah session attach` or the WebUI terminal —
//! and the source of the terminal stream `/pty` and `/terminal` serve. No
//! socket a recorder registers on is a trust boundary: the daemon's
//! `task_manager_sock`, the REST executor's private `tm-*.sock` and the local
//! task manager's socket are all handed to agents (`AH_TASK_MANAGER_SOCKET`,
//! which agents need for their own events and prompt subscription). Naming a
//! session id therefore cannot be what makes a connection that session's
//! recorder, and neither can anything kept in a file: a dynamic-posture Linux
//! sandbox may write wherever the user may (`specs/Sandboxing/
//! Local-Sandboxing-on-Linux.md` §5.4.1, last paragraph).
//!
//! The rule, enforced by [`authorize`] on every listener:
//!
//! * a registration is accepted only from a process the **kernel** attests
//!   runs outside every sandbox ([`ah_ipc::PeerProcess::sandbox_attestation`]:
//!   on Linux, this user in the task manager's own PID namespace — every Agent
//!   Harbor sandbox runs its workload in a new one, which a process cannot
//!   leave). A recorder always runs outside its agent's sandbox: it spawns
//!   the sandbox. A sandboxed agent cannot register as any session's
//!   recorder, whatever it names, presents or writes;
//! * among such processes, a session's live registration is replaced only by
//!   the same [`RecorderControlCapability`] — the same recorder reconnecting
//!   ([`RecorderControlClaim::may_replace`]). The capability is 256 random bits
//!   minted inside the recorder process; only its digest is kept by the task
//!   manager, and only in memory. It keeps two recorders from displacing each
//!   other; it is not what keeps agents out.
//!
//! The converse — a recorder connecting to a listener a sandboxed agent bound
//! at the task manager's path — is refused by the recorder
//! (`ah_ipc::connect_trusted`), and [`authorize_steering`] applies this rule
//! to the recorder's own follower socket.
//!
//! Threat model. Processes running unsandboxed as the same user — an agent
//! launched with `--no-sandbox`, or one started on the host by a service a
//! sandbox can still reach (every posture hides the host's session bus,
//! `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.1) — hold the user's
//! own authority: they may `ah session prompt` any session,
//! read every recording and debug the recorder itself. This rule does not
//! separate them from the user, and does not try to. On Windows the task
//! manager cannot attest a named-pipe peer (see
//! `issues/2026-10-13-windows-cannot-attest-a-recorder-control-peer.org`).

use ah_ipc::{PeerProcess, SandboxAttestation};
use sha2::{Digest, Sha256};

/// Length in bytes of a [`RecorderControlCapability`].
pub const RECORDER_CONTROL_CAPABILITY_LEN: usize = 32;

/// A recorder's identity across its reconnects. See the module documentation.
///
/// `Debug` never prints the secret.
#[derive(Clone, PartialEq, Eq)]
pub struct RecorderControlCapability([u8; RECORDER_CONTROL_CAPABILITY_LEN]);

impl RecorderControlCapability {
    /// Mint a fresh capability from the operating system's CSPRNG.
    pub fn mint() -> Self {
        use rand_core::RngCore as _;
        let mut bytes = [0u8; RECORDER_CONTROL_CAPABILITY_LEN];
        rand_core::OsRng.fill_bytes(&mut bytes);
        Self(bytes)
    }

    /// The capability a registration presented, when it has the right length.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        <[u8; RECORDER_CONTROL_CAPABILITY_LEN]>::try_from(bytes).ok().map(Self)
    }

    /// The secret, for the registration frame only.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// Hex SHA-256 digest: how a registered recorder is identified in the
    /// task manager without keeping the secret.
    pub fn digest_hex(&self) -> String {
        hex::encode(Sha256::digest(self.0))
    }
}

impl std::fmt::Debug for RecorderControlCapability {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RecorderControlCapability(<redacted>)")
    }
}

/// Why a recorder-control registration was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal(String);

impl Refusal {
    /// A refusal for `reason`.
    pub fn new(reason: impl Into<String>) -> Self {
        Self(reason.into())
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refusal {}

/// An authorised registration: what a task manager may register as
/// `session_id`'s recorder, subject to [`Self::may_replace`]. Only
/// [`authorize`] makes one, so a registry that takes a claim cannot be fed an
/// unverified connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecorderControlClaim {
    session_id: String,
    owner_digest: String,
}

impl RecorderControlClaim {
    /// The session the recorder records.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// [`RecorderControlCapability::digest_hex`] of the presented capability:
    /// the recorder's identity.
    pub fn owner_digest(&self) -> &str {
        &self.owner_digest
    }

    /// Whether this claim may take the session from its live registration,
    /// whose owner is `live_owner` (`None`: no live registration). Only the
    /// same recorder may — reconnecting before its old connection was noticed
    /// gone.
    pub fn may_replace(&self, live_owner: Option<&str>) -> bool {
        live_owner.is_none_or(|owner| owner == self.owner_digest)
    }
}

/// Whether `session_id` is a single, ordinary path component — the form every
/// task manager keys its per-session state (and files) by.
pub fn is_safe_session_id(session_id: &str) -> bool {
    !(session_id.is_empty()
        || session_id == "."
        || session_id == ".."
        || session_id.contains(['/', '\\', '\0']))
}

/// Decide a `RegisterRecorderControl` for `session_id` that `peer` sent with
/// the capability bytes `presented`. See the module documentation.
pub fn authorize(
    peer: &PeerProcess,
    session_id: &str,
    presented: &[u8],
) -> Result<RecorderControlClaim, Refusal> {
    if !is_safe_session_id(session_id) {
        return Err(Refusal::new(format!(
            "session id {session_id:?} is not a safe path component"
        )));
    }
    let Some(capability) = RecorderControlCapability::from_bytes(presented) else {
        return Err(Refusal::new("the registration carries no valid capability"));
    };
    require_unsandboxed(peer, "be a session's recorder")?;
    Ok(RecorderControlClaim {
        session_id: session_id.to_string(),
        owner_digest: capability.digest_hex(),
    })
}

/// Decide whether `peer`, connected to a recorder's follower session socket,
/// may steer the session through it: `InjectInput`, `Signal`, `PtyResize` and
/// `DeliverQuestionAnswer`. The same rule as [`authorize`]: only a process the
/// kernel attests runs outside every sandbox. A sandboxed agent's path name
/// for that socket (`AH_CMDTRACE_SESSION_SOCKET`) proves nothing.
pub fn authorize_steering(peer: &PeerProcess) -> Result<(), Refusal> {
    require_unsandboxed(peer, "steer a session")
}

/// Decide whether `peer`, connected to a recorder's follower session socket,
/// may use it at all: follow the output, take the backlog or send a frame.
/// The same rule as [`authorize_steering`]: only a process the kernel attests
/// runs outside every sandbox. The recorder closes any other connection when
/// it accepts it. A recording nested in a sandboxed session only probes that
/// the socket is served (`ah_recorder::passthrough_recorder::session_socket_is_served`),
/// and a connection closed at accept still answers that probe.
pub fn authorize_following(peer: &PeerProcess) -> Result<(), Refusal> {
    require_unsandboxed(peer, "follow a session")
}

fn require_unsandboxed(peer: &PeerProcess, what: &str) -> Result<(), Refusal> {
    match peer.sandbox_attestation() {
        SandboxAttestation::Unsandboxed => Ok(()),
        SandboxAttestation::Sandboxed(reason) => Err(Refusal::new(format!(
            "a sandboxed process cannot {what}: {reason}"
        ))),
        #[cfg(windows)]
        SandboxAttestation::Unknown(reason) => {
            tracing::debug!(
                %reason,
                "peer not attested to {what}: Windows has no attestation"
            );
            Ok(())
        }
        #[cfg(not(windows))]
        SandboxAttestation::Unknown(reason) => Err(Refusal::new(format!(
            "the connecting process could not be attested to run outside every sandbox: {reason}"
        ))),
    }
}

// Every test here attests a peer over a Unix-domain socket pair.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[cfg(unix)]
    async fn own_process_peer() -> (PeerProcess, tokio::net::UnixStream, tokio::net::UnixStream) {
        let (client, server) = tokio::net::UnixStream::pair().expect("socketpair");
        (PeerProcess::of_unix_stream(&server), client, server)
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn only_an_attested_peer_with_a_capability_is_authorised() {
        let owner = RecorderControlCapability::mint();
        let other = RecorderControlCapability::mint();
        assert_ne!(owner, other, "two mints must differ");
        let (peer, _client, _server) = own_process_peer().await;

        let claim =
            authorize(&peer, "ses-a", owner.as_bytes()).expect("this process is unsandboxed");
        assert_eq!(claim.session_id(), "ses-a");
        assert_eq!(claim.owner_digest(), owner.digest_hex());
        assert!(claim.may_replace(None), "an unheld session may be taken");
        assert!(
            claim.may_replace(Some(&owner.digest_hex())),
            "the same recorder reconnects"
        );
        assert!(
            !claim.may_replace(Some(&other.digest_hex())),
            "a live recorder of another identity keeps the session"
        );

        assert!(authorize(&peer, "ses-a", b"").is_err(), "no capability");
        assert!(
            authorize(&peer, "../ses-a", owner.as_bytes()).is_err(),
            "unsafe id"
        );
        assert!(
            authorize(&PeerProcess::unknown(), "ses-a", owner.as_bytes()).is_err(),
            "a peer the kernel did not describe is never authorised"
        );
        assert!(!format!("{owner:?}").contains(&hex::encode(owner.as_bytes())));
    }

    /// Only a process the kernel attests unsandboxed may follow a session; a
    /// peer the kernel did not describe may not (this process may: the
    /// control).
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn only_an_attested_unsandboxed_process_may_follow() {
        let (peer, _client, _server) = own_process_peer().await;
        assert!(
            authorize_following(&peer).is_ok(),
            "this process is unsandboxed"
        );
        assert!(
            authorize_following(&PeerProcess::unknown()).is_err(),
            "a peer the kernel did not describe never follows"
        );
    }

    /// A connection that a process under a Seatbelt profile left to its child
    /// before it exited may neither register as a recorder nor steer; an
    /// ordinary client may (the control).
    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_connection_left_to_a_sandboxed_child_is_refused() {
        let (ordinary, _client, _server) = own_process_peer().await;
        assert!(
            authorize_steering(&ordinary).is_ok(),
            "an ordinary client must be admitted"
        );
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("follower.sock");
        let listener = tokio::net::UnixListener::bind(&path).expect("bind");
        let mut left =
            ah_ipc::peer::seatbelt_peer::spawn_and_leave_to_child(&path).expect("spawn the peer");
        let (server, _) =
            tokio::time::timeout(std::time::Duration::from_secs(30), listener.accept())
                .await
                .expect("the peer connects within 30s")
                .expect("accept");
        let peer = PeerProcess::of_unix_stream(&server);
        assert_eq!(peer.pid(), Some(left.connector_pid() as i32));
        assert!(left.wait_connector().expect("the connector exits"));
        // A peek that does not wait: EAGAIN while the child holds the
        // connection, 0 once it is closed.
        let mut byte = [0u8; 1];
        // SAFETY: `byte` is valid for a write of one byte; the descriptor is
        // the stream's for the duration of the call.
        let read = unsafe {
            libc::recv(
                std::os::fd::AsRawFd::as_raw_fd(&server),
                byte.as_mut_ptr().cast(),
                1,
                libc::MSG_PEEK | libc::MSG_DONTWAIT,
            )
        };
        assert!(
            read == -1 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock,
            "the child must still hold the connection"
        );
        assert!(
            authorize_steering(&peer).is_err(),
            "a connection left to a sandboxed child must not steer"
        );
        let capability = RecorderControlCapability::mint();
        assert!(
            authorize(&peer, "ses-a", capability.as_bytes()).is_err(),
            "a connection left to a sandboxed child must not register as a recorder"
        );
    }

    /// The process shape of every Linux sandbox: a new user and PID
    /// namespace. It is refused whatever capability it presents.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_process_in_a_nested_pid_namespace_is_never_authorised() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("tm.sock");
        let listener = tokio::net::UnixListener::bind(&path).expect("bind");
        let nested =
            ah_ipc::peer::nested_namespace_peer::spawn(&path, b"x").expect("fork the nested peer");
        let (server, _) = listener.accept().await.expect("accept");
        let peer = PeerProcess::of_unix_stream(&server);
        let refusal = authorize(&peer, "ses-a", RecorderControlCapability::mint().as_bytes())
            .expect_err("a sandboxed peer must be refused");
        assert!(refusal.to_string().contains("sandboxed"), "{refusal}");
        drop(server);
        assert_eq!(nested.wait().expect("wait"), 0);
    }
}
