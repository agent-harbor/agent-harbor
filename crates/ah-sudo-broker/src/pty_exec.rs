// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-pty-exec`: the shared PTY/FD/signal forwarding helper used by BOTH
//! privileged-execution backends so the terminal illusion is identical
//! regardless of which one runs an approved command (Sudo-Broker M7).
//!
//! Two backends:
//!
//! * [`Backend::Sudo`] — the per-session fallback: runs the command itself
//!   under `sudo -n`, wiring the shim's stdin/stdout/stderr FDs straight to the
//!   child (reuses [`crate::arming::run_approved`]). The broker holds the sudo
//!   timestamp (arm once, run many).
//! * [`Backend::Daemon`] — the preferred path when a privileged
//!   `ah-fs-snapshots-daemon` is reachable: the broker mints a single-use
//!   `decision_token`, registers it with the daemon (binding it to the canonical
//!   command + requested identity), and sends a `RunElevated` request carrying
//!   the same stdio FDs via `SCM_RIGHTS`. The child's stdio is therefore wired
//!   to the *same* descriptors the shim passed, and its exit status is relayed
//!   back over a broker-owned session socket — giving an identical terminal
//!   illusion and a faithful exit code without the broker ever holding a
//!   password (the daemon is already privileged; approval alone authorizes it).
//!
//! Both backends return the child's exit status code so the broker can audit it
//! and propagate it to the agent.

use std::io::Read;
use std::os::unix::io::RawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_core::task_manager_wire::TaskManagerMessage;
use ah_fs_snapshots_daemon::client::DaemonClient;
use ah_fs_snapshots_daemon::types::{DecisionTokenRegistration, RunElevatedRequest};
use ssz::Decode;

use crate::{RunAsIdentity, SudoInvocation};

const RUN_ELEVATED_ARG0_ENV: &str = "AH_RUN_ELEVATED_ARG0";

/// Which privileged-execution backend runs an approved command. Both reuse the
/// identical FD-forwarding path so the terminal illusion is the same.
pub enum Backend {
    /// Fallback: run the command under `sudo -n` in the broker process.
    Sudo,
    /// Preferred: route the run through the privileged daemon, identified by
    /// its Unix-socket path.
    Daemon {
        /// Path to the `ah-fs-snapshots-daemon` socket.
        socket_path: PathBuf,
    },
}

impl Backend {
    /// Choose a backend for this invocation. Routes through the daemon when
    /// `use_daemon` is set AND a daemon socket is reachable; otherwise falls
    /// back to `sudo -n`. The daemon socket is taken from `daemon_socket`
    /// (an explicit override) or the standard `AH_FS_SNAPSHOTS_DAEMON_SOCKET` /
    /// default resolution used by [`DaemonClient::new`].
    pub fn select(use_daemon: bool, daemon_socket: Option<&Path>) -> Backend {
        if !use_daemon {
            return Backend::Sudo;
        }
        // Resolve the candidate socket path.
        let candidate: Option<PathBuf> = daemon_socket
            .map(|p| p.to_path_buf())
            .or_else(|| std::env::var_os(DaemonClient::SOCKET_ENV_VAR).map(PathBuf::from))
            .or_else(|| {
                let p = ah_fs_snapshots_daemon::client::get_default_socket_path();
                if p.is_empty() {
                    None
                } else {
                    Some(PathBuf::from(p))
                }
            });
        match candidate {
            Some(p) if p.exists() => Backend::Daemon { socket_path: p },
            _ => Backend::Sudo,
        }
    }
}

/// Run an approved invocation through the chosen backend, wiring `stdio_fds`
/// (the shim's stdin/stdout/stderr) to the child. Returns the child's exit
/// status code.
///
/// `env` is the environment to give a daemon-run child (the broker forwards a
/// minimal, policy-relevant environment); it is ignored by the `Sudo` backend,
/// which inherits the broker's environment exactly as M1 did.
pub fn run(
    backend: &Backend,
    inv: &SudoInvocation,
    cwd: &str,
    stdio_fds: &[RawFd],
    env: &[(String, String)],
) -> std::io::Result<i32> {
    match backend {
        Backend::Sudo => {
            crate::arming::run_approved(&inv.program, &inv.argv, &inv.run_as, Some(cwd), stdio_fds)
        }
        Backend::Daemon { socket_path } => run_via_daemon(socket_path, inv, cwd, stdio_fds, env),
    }
}

/// The daemon backend: mint + register a single-use decision token, then send a
/// `RunElevated` request with the shim's FDs and a broker-owned session socket
/// that captures the relayed `ExitStatus`.
fn run_via_daemon(
    socket_path: &Path,
    inv: &SudoInvocation,
    cwd: &str,
    stdio_fds: &[RawFd],
    env: &[(String, String)],
) -> std::io::Result<i32> {
    if stdio_fds.len() < 3 {
        return Err(std::io::Error::other(
            "daemon backend requires stdin/stdout/stderr fds",
        ));
    }

    // SECURITY: an unresolvable run-as user is refused here, before the
    // daemon is contacted. It used to fall back to uid 0, so `sudo -u <typo>`
    // ran the approved command as root (root-test-daemon item 4).
    let (uid, gid) = target_identity(&inv.run_as).map_err(std::io::Error::other)?;
    let canonical = inv.canonical_command().into_bytes();
    let token = mint_token();

    let client = DaemonClient::with_socket_path(socket_path);

    // Register the capability BEFORE running, binding the token to this exact
    // command + identity. The daemon validates+consumes it on the RunElevated.
    client
        .register_decision_token(DecisionTokenRegistration {
            decision_token: token.clone(),
            canonical_command: canonical.clone(),
            run_as_uid: uid,
            run_as_gid: gid,
        })
        .map_err(|e| std::io::Error::other(format!("daemon token registration failed: {e}")))?;

    // A broker-owned session socket the daemon connects back to for the exit
    // status relay. Created in a fresh temp path; removed on drop.
    let exit_listener = ExitStatusListener::bind()?;

    let mut request_env: Vec<(Vec<u8>, Vec<u8>)> = env
        .iter()
        .map(|(k, v)| (k.clone().into_bytes(), v.clone().into_bytes()))
        .collect();
    if let Some(arg0) = inv.argv.first() {
        request_env.push((
            RUN_ELEVATED_ARG0_ENV.as_bytes().to_vec(),
            arg0.clone().into_bytes(),
        ));
    }

    let request = RunElevatedRequest {
        argv: daemon_argv(inv),
        env: request_env,
        workdir: cwd.as_bytes().to_vec(),
        run_as_uid: uid,
        run_as_gid: gid,
        decision_token: token,
        canonical_command: canonical,
        // Mode 1: pass the shim's stdin/stdout/stderr straight through, so the
        // child shares the agent's terminal exactly as the `sudo -n` path does.
        stdio_mode: 1,
        fd_count: 3,
        session_socket: exit_listener.path().as_os_str().as_encoded_bytes().to_vec(),
    };

    client
        .run_elevated_with_fds(request, &stdio_fds[..3])
        .map_err(|e| std::io::Error::other(format!("daemon RunElevated failed: {e}")))?;

    // Block until the daemon relays the child's exit status (or the relay
    // socket closes). The daemon returns immediately after spawn, so the exit
    // status arrives asynchronously over the session socket.
    Ok(exit_listener.wait_for_exit_status())
}

fn daemon_argv(inv: &SudoInvocation) -> Vec<Vec<u8>> {
    let mut argv = Vec::with_capacity(inv.argv.len().max(1));
    argv.push(inv.program.to_string_lossy().into_owned());
    argv.extend(inv.argv.iter().skip(1).cloned());
    argv.into_iter().map(|s| s.into_bytes()).collect()
}

/// The uid and gid a run-as identity names. A named user must resolve
/// through the password database, and sudo's numeric form `#<uid>` (decimal
/// digits only) through the uid lookup; anything else is refused with sudo's
/// "unknown user" wording, never mapped to root, so a user the database does
/// not know cannot become uid 0.
fn target_identity(run_as: &RunAsIdentity) -> Result<(u32, u32), String> {
    match run_as {
        RunAsIdentity::Root => Ok((0, 0)),
        RunAsIdentity::User(name) => resolve_user(name).ok_or_else(|| {
            format!(
                "sudo: unknown user {name}: the run-as user does not resolve, so the command \
                 is refused (it is never run as root instead)"
            )
        }),
    }
}

/// Resolve a run-as user to (uid, gid): a name through `getpwnam_r`, or
/// sudo's `#<uid>` through `getpwuid_r` (`nix::unistd::User`, the reentrant
/// calls: the broker serves each connection on its own thread, and the
/// non-reentrant `getpwnam` would share one static buffer between them).
/// `None` when the database has no such entry, the lookup fails, or the
/// `#` form is not plain decimal digits (`#+0` and `#-1` are refused).
fn resolve_user(name: &str) -> Option<(u32, u32)> {
    use nix::unistd::{Uid, User};
    let user = if let Some(number) = name.strip_prefix('#') {
        if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let uid: u32 = number.parse().ok()?;
        User::from_uid(Uid::from_raw(uid)).ok()??
    } else {
        if name.is_empty() || name.contains('\0') {
            return None;
        }
        User::from_name(name).ok()??
    };
    Some((user.uid.as_raw(), user.gid.as_raw()))
}

/// Mint a random single-use decision token (32 bytes of OS randomness, hex).
fn mint_token() -> Vec<u8> {
    let mut bytes = [0u8; 32];
    // The `getrandom` crate abstracts over every host RNG the broker runs on:
    // Linux `getrandom(2)`, macOS/BSD `getentropy(2)`, Windows `BCryptGenRandom`.
    // On the extremely rare failure path we fall back to a pid/time mix so the
    // caller still gets a token; the daemon rejects duplicate tokens anyway.
    if getrandom::fill(&mut bytes).is_err() {
        let pid = std::process::id() as u64;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = ((pid ^ nanos).rotate_left(i as u32) & 0xff) as u8;
        }
    }
    let mut out = String::with_capacity(64);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out.into_bytes()
}

/// A single-shot Unix listener that captures the daemon's relayed `ExitStatus`.
struct ExitStatusListener {
    listener: UnixListener,
    path: PathBuf,
}

impl ExitStatusListener {
    /// Bind a session socket at a fresh path under the runtime base.
    fn bind() -> std::io::Result<Self> {
        let base = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .or_else(|| std::env::var_os("TMPDIR").map(PathBuf::from).filter(|p| p.is_dir()))
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        let suffix = String::from_utf8_lossy(&mint_token()).into_owned();
        let path = base.join(format!("ah-sudo-exit.{}", &suffix[..16.min(suffix.len())]));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        Ok(Self { listener, path })
    }

    fn path(&self) -> &Path {
        &self.path
    }

    /// Accept the daemon's relay connection and read frames until an
    /// `ExitStatus` arrives; returns its code, or `1` if the socket closed
    /// without one. A read timeout guards against a daemon that never connects.
    fn wait_for_exit_status(&self) -> i32 {
        self.listener
            .set_nonblocking(false)
            .ok()
            .and_then(|_| self.accept_with_timeout())
            .map(|mut stream| read_exit_status(&mut stream))
            .unwrap_or(1)
    }

    /// Accept one connection, polling with a bounded deadline so a missing
    /// daemon connection cannot hang the broker thread forever.
    fn accept_with_timeout(&self) -> Option<UnixStream> {
        self.listener.set_nonblocking(true).ok()?;
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => return Some(stream),
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if std::time::Instant::now() >= deadline {
                        return None;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => return None,
            }
        }
    }
}

impl Drop for ExitStatusListener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Read length-prefixed `TaskManagerMessage` frames from `stream` until an
/// `ExitStatus` is seen; returns its code (or `1` on EOF / error).
fn read_exit_status(stream: &mut UnixStream) -> i32 {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(120)));
    loop {
        let mut len_buf = [0u8; 4];
        if stream.read_exact(&mut len_buf).is_err() {
            return 1;
        }
        let len = u32::from_le_bytes(len_buf) as usize;
        if len > 16 * 1024 * 1024 {
            return 1;
        }
        let mut body = vec![0u8; len];
        if stream.read_exact(&mut body).is_err() {
            return 1;
        }
        match TaskManagerMessage::from_ssz_bytes(&body) {
            Ok(TaskManagerMessage::ExitStatus(code)) => return code as i32,
            Ok(_) => continue,
            Err(_) => return 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// root-test-daemon item 4: a `sudo -u` user the password database does
    /// not know was mapped to uid 0, so the daemon backend registered a token
    /// for root and ran the approved command as root. The broker must refuse
    /// before it contacts the daemon at all: a stand-in daemon socket here
    /// records any connection. Red before: the broker connected and sent a
    /// registration for uid 0.
    #[test]
    fn an_unresolved_run_as_user_is_refused_before_the_daemon_is_contacted() {
        use std::os::unix::io::AsRawFd;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let temp = tempfile::tempdir().expect("temp dir");
        let socket = temp.path().join("daemon.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let contacted = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&contacted);
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = Arc::clone(&stop);
        let server = std::thread::spawn(move || {
            while !stopping.load(Ordering::SeqCst) {
                match listener.accept() {
                    // Answer nothing: the client gets an error at once.
                    Ok((stream, _)) => {
                        seen.store(true, Ordering::SeqCst);
                        drop(stream);
                    }
                    Err(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
                }
            }
            // A connection still queued, unaccepted, when the client returned
            // counts too.
            if listener.accept().is_ok() {
                seen.store(true, Ordering::SeqCst);
            }
        });

        let null = std::fs::File::open("/dev/null").expect("/dev/null");
        let fds = [null.as_raw_fd(), null.as_raw_fd(), null.as_raw_fd()];
        let inv = SudoInvocation {
            front_end: crate::ElevationKind::Sudo,
            program: std::path::PathBuf::from("/usr/bin/id"),
            argv: vec!["id".to_string()],
            run_as: RunAsIdentity::User("ahfix-no-such-user-7c1d".to_string()),
            cwd: std::path::PathBuf::from("/"),
            peer: crate::PeerIdentity {
                uid: Some(1000),
                gid: Some(1000),
                sid: None,
            },
        };
        let result = run_via_daemon(&socket, &inv, "/", &fds, &[]);
        stop.store(true, Ordering::SeqCst);
        server.join().expect("server thread");

        assert!(result.is_err(), "an unresolved run-as user must be refused");
        assert!(
            !contacted.load(Ordering::SeqCst),
            "the broker contacted the daemon for an unresolved run-as user \
             (it would have registered a token for uid 0): {result:?}"
        );
    }

    #[test]
    fn run_as_identities_resolve_or_are_refused() {
        assert_eq!(target_identity(&RunAsIdentity::Root), Ok((0, 0)));
        assert!(target_identity(&RunAsIdentity::User("ahfix-no-such-user-7c1d".into())).is_err());
        assert!(target_identity(&RunAsIdentity::User("#not-a-number".into())).is_err());
        assert!(target_identity(&RunAsIdentity::User("nul\0byte".into())).is_err());
        // The `#` form takes plain decimal digits only: these would otherwise
        // parse to uid 0 (or wrap) and show the approver no "root".
        for odd in ["#", "#+0", "#-1", "#4294967296", "# 0", "#0x0"] {
            assert!(
                target_identity(&RunAsIdentity::User(odd.into())).is_err(),
                "{odd:?}"
            );
        }
        assert!(target_identity(&RunAsIdentity::User("#4294967295".into())).is_err());
        // `root` and `#0` name uid 0 explicitly, through the database.
        assert_eq!(
            target_identity(&RunAsIdentity::User("#0".into())).map(|(u, _)| u),
            Ok(0)
        );
        assert_eq!(
            target_identity(&RunAsIdentity::User("root".into())).map(|(u, _)| u),
            Ok(0)
        );
    }

    #[test]
    fn select_falls_back_to_sudo_when_disabled() {
        assert!(matches!(Backend::select(false, None), Backend::Sudo));
    }

    #[test]
    fn select_falls_back_to_sudo_when_socket_missing() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope.sock");
        assert!(matches!(
            Backend::select(true, Some(&missing)),
            Backend::Sudo
        ));
    }

    #[test]
    fn select_routes_to_daemon_when_socket_present() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("daemon.sock");
        let _l = UnixListener::bind(&sock).unwrap();
        match Backend::select(true, Some(&sock)) {
            Backend::Daemon { socket_path } => assert_eq!(socket_path, sock),
            Backend::Sudo => panic!("should route to daemon when socket present"),
        }
    }

    #[test]
    fn minted_tokens_are_unique_and_hex() {
        let a = mint_token();
        let b = mint_token();
        assert_ne!(a, b);
        assert_eq!(a.len(), 64);
        assert!(a.iter().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn daemon_argv_uses_canonical_program_and_preserves_args() {
        let inv = SudoInvocation {
            front_end: crate::ElevationKind::Sudo,
            program: PathBuf::from("/nix/store/coreutils/bin/echo"),
            argv: vec!["echo".to_string(), "daemon-hello".to_string()],
            run_as: RunAsIdentity::Root,
            cwd: PathBuf::from("/tmp"),
            peer: crate::PeerIdentity {
                uid: Some(1000),
                gid: Some(1000),
                sid: None,
            },
        };

        let argv = daemon_argv(&inv);
        assert_eq!(
            argv,
            vec![
                b"/nix/store/coreutils/bin/echo".to_vec(),
                b"daemon-hello".to_vec()
            ]
        );
    }
}
