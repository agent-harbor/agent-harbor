// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Who may register as a session's PTY recorder.
//!
//! A recorder's control connection
//! ([`crate::task_manager_wire::TaskManagerMessage::RegisterRecorderControl`])
//! is the route a session's interactive input travels down — `ah session
//! prompt`, keystrokes typed into `ah session attach` or the WebUI terminal —
//! and the source of the terminal stream `/pty` and `/terminal` serve. The
//! daemon's `task_manager_sock` is not a trust boundary for it: the same socket
//! is handed to every agent (`AH_TASK_MANAGER_SOCKET`, which agents need for
//! their own events and prompt subscription), so naming a session id cannot be
//! what makes a connection that session's recorder. Otherwise the agent of one
//! session could register as another session's recorder, receive its input and
//! write into its terminal stream.
//!
//! The authority is a per-session [`RecorderControlCapability`]:
//!
//! * it is 256 random bits minted **inside the recorder process**, before that
//!   process opens any connection that names the session and before it spawns
//!   the agent. It is never put in an environment variable, an argument or a
//!   file, so the agent, a child of the recorder that inherits its environment,
//!   never sees it;
//! * only its SHA-256 digest leaves the process, written with `O_EXCL` to
//!   [`RECORDER_CONTROL_BINDING_FILE_NAME`] in the session's directory under
//!   the recordings root. That directory is outside every sandbox's write
//!   carve-out, and creating the binding is the *only* way to claim a session:
//!   the daemon verifies a presented capability against an existing binding
//!   and never creates one itself, so a connection that can reach the socket
//!   but cannot write the recordings root cannot claim any session — not even
//!   one whose recorder has not bound yet;
//! * the binding outlives the daemon, so a recorder reconnecting to a
//!   restarted daemon proves itself with the same capability, and nothing can
//!   take the session over in the gap.
//!
//! The digest is not secret (it is a one-way function of 256 random bits), so
//! the binding file may be readable; it must only not be writable by agents.

use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// File, in a session's directory under the recordings root, holding the
/// hex SHA-256 digest of the session's [`RecorderControlCapability`].
pub const RECORDER_CONTROL_BINDING_FILE_NAME: &str = "recorder-control.sha256";

/// Length in bytes of a [`RecorderControlCapability`].
pub const RECORDER_CONTROL_CAPABILITY_LEN: usize = 32;

/// A session's recorder-control capability. See the module documentation.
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

    /// Hex SHA-256 digest: what the binding file holds, and how a registered
    /// recorder is identified in the daemon without keeping the secret.
    pub fn digest_hex(&self) -> String {
        hex::encode(Sha256::digest(self.0))
    }
}

impl std::fmt::Debug for RecorderControlCapability {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RecorderControlCapability(<redacted>)")
    }
}

/// Where `session_id`'s binding lives under `recordings_dir`.
///
/// Errors for an id that is not a single path component, so a crafted id can
/// never point the binding (or its verification) outside the session's own
/// directory.
pub fn binding_path(recordings_dir: &Path, session_id: &str) -> io::Result<PathBuf> {
    let unsafe_id = session_id.is_empty()
        || session_id == "."
        || session_id == ".."
        || session_id.contains(['/', '\\', '\0']);
    if unsafe_id {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("session id {session_id:?} is not a safe path component"),
        ));
    }
    Ok(recordings_dir.join(session_id).join(RECORDER_CONTROL_BINDING_FILE_NAME))
}

/// What [`bind`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindOutcome {
    /// This call created the binding.
    Bound,
    /// The session was already bound to this same capability.
    AlreadyBound,
    /// The session's previous recorder had exited; its binding was replaced.
    Rebound,
}

/// Bind `session_id` to `capability`: create the binding file exclusively.
///
/// An existing binding to a *different* capability is refused
/// ([`io::ErrorKind::PermissionDenied`]) while the recorder that created it is
/// alive: whoever bound first is the session's recorder. A binding whose
/// recorder has exited is replaced, so a recorder that runs again under the
/// same session id (a resumed session) can take it over. That rule is not what
/// keeps an agent out — creating or replacing a binding needs write access to
/// the recordings root, which is the actual boundary — it only stops two live
/// recorders from fighting over one session.
pub fn bind(
    recordings_dir: &Path,
    session_id: &str,
    capability: &RecorderControlCapability,
) -> io::Result<BindOutcome> {
    let path = binding_path(recordings_dir, session_id)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let digest = capability.digest_hex();
    let contents = format!("{digest}\n{}\n", std::process::id());
    match open_exclusive(&path) {
        Ok(mut file) => {
            file.write_all(contents.as_bytes())?;
            file.sync_all()?;
            Ok(BindOutcome::Bound)
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let existing = read_binding(&path)?;
            if existing.digest == digest {
                return Ok(BindOutcome::AlreadyBound);
            }
            if existing.owner_pid.is_some_and(process_is_alive) || existing.owner_pid.is_none() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "session {session_id} is bound to another recorder that is still running \
                         ({})",
                        path.display()
                    ),
                ));
            }
            // The previous recorder is gone: replace its binding atomically.
            let staging = path.with_extension(format!("{}.tmp", std::process::id()));
            let _ = std::fs::remove_file(&staging);
            let mut file = open_exclusive(&staging)?;
            file.write_all(contents.as_bytes())?;
            file.sync_all()?;
            std::fs::rename(&staging, &path)?;
            Ok(BindOutcome::Rebound)
        }
        Err(error) => Err(error),
    }
}

fn open_exclusive(path: &Path) -> io::Result<std::fs::File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path)
}

#[cfg(unix)]
fn process_is_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: signal 0 performs only the existence and permission check.
    let rc = unsafe { libc::kill(pid, 0) };
    rc == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// No portable liveness probe: never take over a binding.
#[cfg(not(unix))]
fn process_is_alive(_pid: u32) -> bool {
    true
}

/// The daemon's answer to a presented capability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The capability matches the session's binding. Carries its digest, the
    /// identity the daemon registers the recorder under.
    Authorized {
        /// [`RecorderControlCapability::digest_hex`] of the presented capability.
        digest: String,
    },
    /// The session has no binding, so nobody may register as its recorder.
    Unbound,
    /// The registration presented no capability, or the wrong one.
    Mismatch,
}

/// Check `presented` against `session_id`'s binding. Never creates a binding.
pub fn verify(recordings_dir: &Path, session_id: &str, presented: &[u8]) -> io::Result<Verdict> {
    let path = binding_path(recordings_dir, session_id)?;
    let bound = match read_binding(&path) {
        Ok(bound) => bound.digest,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Verdict::Unbound),
        Err(error) => return Err(error),
    };
    let Some(capability) = RecorderControlCapability::from_bytes(presented) else {
        return Ok(Verdict::Mismatch);
    };
    let digest = capability.digest_hex();
    if digest == bound {
        Ok(Verdict::Authorized { digest })
    } else {
        Ok(Verdict::Mismatch)
    }
}

/// A parsed binding file: the digest, then the pid of the recorder that
/// wrote it.
struct Binding {
    digest: String,
    owner_pid: Option<u32>,
}

fn read_binding(path: &Path) -> io::Result<Binding> {
    let mut contents = String::new();
    std::fs::File::open(path)?
        // A digest and a pid; anything longer is not a binding.
        .take(256)
        .read_to_string(&mut contents)?;
    let mut lines = contents.lines();
    Ok(Binding {
        digest: lines.next().unwrap_or_default().trim().to_string(),
        owner_pid: lines.next().and_then(|pid| pid.trim().parse().ok()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bind_is_exclusive_and_verify_never_binds() {
        let dir = tempfile::tempdir().expect("tempdir");
        let owner = RecorderControlCapability::mint();
        let intruder = RecorderControlCapability::mint();
        assert_ne!(owner, intruder, "two mints must differ");

        assert_eq!(
            verify(dir.path(), "ses-a", owner.as_bytes()).unwrap(),
            Verdict::Unbound,
            "an unbound session authorises nobody"
        );
        assert!(
            !binding_path(dir.path(), "ses-a").unwrap().exists(),
            "verification must never create a binding"
        );

        assert_eq!(
            bind(dir.path(), "ses-a", &owner).unwrap(),
            BindOutcome::Bound
        );
        assert_eq!(
            bind(dir.path(), "ses-a", &owner).unwrap(),
            BindOutcome::AlreadyBound
        );
        let refused = bind(dir.path(), "ses-a", &intruder).expect_err("rebinding must fail");
        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);

        assert_eq!(
            verify(dir.path(), "ses-a", owner.as_bytes()).unwrap(),
            Verdict::Authorized {
                digest: owner.digest_hex()
            }
        );
        assert_eq!(
            verify(dir.path(), "ses-a", intruder.as_bytes()).unwrap(),
            Verdict::Mismatch
        );
        assert_eq!(verify(dir.path(), "ses-a", b"").unwrap(), Verdict::Mismatch);
        assert!(binding_path(dir.path(), "../ses-a").is_err());

        // A binding whose recorder has exited is taken over by the next one.
        let path = binding_path(dir.path(), "ses-a").unwrap();
        std::fs::write(&path, format!("{}\n{}\n", owner.digest_hex(), u32::MAX - 1)).unwrap();
        #[cfg(unix)]
        {
            assert_eq!(
                bind(dir.path(), "ses-a", &intruder).unwrap(),
                BindOutcome::Rebound
            );
            assert_eq!(
                verify(dir.path(), "ses-a", intruder.as_bytes()).unwrap(),
                Verdict::Authorized {
                    digest: intruder.digest_hex()
                }
            );
        }
        assert!(!format!("{owner:?}").contains(&hex::encode(owner.as_bytes())));
    }
}
