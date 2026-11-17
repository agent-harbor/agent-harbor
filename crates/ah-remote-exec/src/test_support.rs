// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reusable test fixtures for SSH integration tests.
//!
//! This module is gated behind the `test-support` feature so it is compiled
//! only for tests (in this crate and downstream crates that opt in). It
//! provides [`LocalSshd`], a throwaway OpenSSH server that:
//!
//! * generates an ephemeral host key and an ephemeral user keypair into a
//!   temp dir,
//! * writes an `authorized_keys` allowing that user key,
//! * starts `sshd` in the foreground on a dynamically-allocated loopback port,
//!   and
//! * yields a [`RemoteHost`] (key-file auth, host-key checking disabled)
//!   pointed at `127.0.0.1:<port>` for the current user.
//!
//! Existing real-SSH tests assume an *external* server gated by
//! `AH_SSH_TESTS=1`; this fixture replaces that assumption with a hermetic,
//! per-test server so loopback tests run unconditionally in the Nix dev shell
//! (which provides `sshd` / `ssh-keygen`). See
//! `specs/SSH-Remote-Sessions.md` §10 ("Prerequisite — local sshd
//! fixture").

use crate::config::{RemoteHost, SshConfig};
use ah_domain_types::OperatingSystem;
use ah_process_output::ReliableOutput;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Resolve the `sshd` binary, honouring an `AH_TEST_SSHD_BINARY` override.
///
/// OpenSSH refuses to start unless invoked via an absolute path, so we resolve
/// a bare `sshd` against `PATH` (and a couple of well-known sbin locations) to
/// an absolute path before spawning.
fn sshd_binary() -> PathBuf {
    if let Some(p) = std::env::var_os("AH_TEST_SSHD_BINARY") {
        return PathBuf::from(p);
    }
    resolve_absolute("sshd").unwrap_or_else(|| PathBuf::from("sshd"))
}

/// The variable that marks a spawned child as leaving the command-trace
/// session: a shim that propagates itself into everything the test process
/// starts leaves a child that carries it out (in a session that only traces).
/// `stackable_hooks::auto_propagation::LEAVE_MARKER`.
const LEAVE_SESSION_MARKER: &str = "AH_CMDTRACE_DISABLE_AUTO_PROPAGATION";

/// A command for the daemon under test, outside the session the test runs in.
///
/// A private sshd is not a traced command: `sshd-auth` runs under a seccomp
/// filter, and the shim in a process that makes `getppid`, `socket` or
/// `connect` there kills it (a test-built `sshd-auth` crashed 122 times on a
/// fleet host with the shim loaded,
/// `issues/2026-11-14-localsshd-test-fixture-starts-sshd-with-the-command-trace-shim-preloaded.org`).
/// So the daemon is started with the marker, and the shim of a test process
/// that runs under one leaves it out. Tests that want the shim on the remote
/// side pass it through the session environment (`start_with_session_env`).
fn sshd_command(sshd: &Path) -> Command {
    let mut command = Command::new(sshd);
    command.env(LEAVE_SESSION_MARKER, "1");
    command
}

/// Resolve a program name to an absolute path by scanning `PATH` plus the
/// common sbin directories where `sshd` typically lives.
fn resolve_absolute(program: &str) -> Option<PathBuf> {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(program);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    for dir in [
        "/run/current-system/sw/bin",
        "/usr/sbin",
        "/sbin",
        "/usr/bin",
    ] {
        let candidate = Path::new(dir).join(program);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Resolve the `ssh-keygen` binary, honouring an `AH_TEST_SSH_KEYGEN_BINARY`
/// override.
fn ssh_keygen_binary() -> PathBuf {
    std::env::var_os("AH_TEST_SSH_KEYGEN_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("ssh-keygen"))
}

/// Return `true` if `sshd` parses a config containing `fragment` without error.
///
/// Used to feature-detect sshd_config keywords that only exist on newer OpenSSH
/// (e.g. `PerSourcePenalties`, added in 9.8): an older sshd rejects the unknown
/// keyword and refuses to start, so we must only emit it when accepted. Probes
/// the *real* resolved binary (via `sshd -t`) rather than guessing from a
/// version string, so an ssh/sshd package mismatch can't misfire. A valid
/// `HostKey` is required for `-t` to reach keyword validation.
fn sshd_accepts_config(sshd: &Path, host_key: &Path, fragment: &str) -> bool {
    let Ok(dir) = tempfile::tempdir() else {
        return false;
    };
    let probe = dir.path().join("probe_sshd_config");
    let contents = format!("HostKey {}\n{fragment}", host_key.display());
    if std::fs::write(&probe, contents).is_err() {
        return false;
    }
    Command::new(sshd)
        .arg("-t")
        .arg("-f")
        .arg(&probe)
        .reliable_output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// A throwaway local `sshd` instance for integration tests.
///
/// The server, its keys, and its config all live under a [`tempfile::TempDir`]
/// owned by this struct; dropping it kills the `sshd` process and removes the
/// directory. Use [`LocalSshd::remote_host`] to obtain a [`RemoteHost`] that
/// authenticates with the generated key.
pub struct LocalSshd {
    child: Child,
    port: u16,
    username: String,
    user_key: PathBuf,
    host_key: PathBuf,
    _dir: tempfile::TempDir,
}

impl LocalSshd {
    /// Start a local `sshd` on a dynamically-chosen loopback port.
    ///
    /// Returns `Err` with a human-readable reason when `sshd`/`ssh-keygen` are
    /// unavailable or the server fails to come up — callers in environments
    /// without an sshd should surface that reason rather than silently passing.
    pub fn start() -> Result<Self, String> {
        Self::start_with(&[], &[])
    }

    /// Like [`start`](Self::start), but every session this server starts gets
    /// `session_env` set in its environment, overriding what the login would
    /// set (`HOME` included). This is the sshd_config `SetEnv` keyword
    /// (<https://man.openbsd.org/sshd_config#SetEnv>), which sshd applies after
    /// the variables it derives from the account, so the remote side of a test
    /// session can be given a throwaway home instead of the developer's.
    ///
    /// Fails, rather than starting a server without the variables, when the
    /// resolved `sshd` does not accept `SetEnv` (an older OpenSSH) or a value
    /// cannot be written into sshd_config (a `"`, `\` or control character).
    pub fn start_with_session_env(session_env: &[(String, String)]) -> Result<Self, String> {
        Self::start_with(session_env, &[])
    }

    /// [`Self::start`] that also accepts each public key line in `extra` (an
    /// OpenSSH `authorized_keys` line), besides the fixture's own user key:
    /// a key minted by the code under test authenticates against this server
    /// and no other.
    pub fn start_with_authorized_keys(extra: &[&str]) -> Result<Self, String> {
        Self::start_with(&[], extra)
    }

    /// [`Self::start_with_session_env`] and [`Self::start_with_authorized_keys`]
    /// in one.
    fn start_with(session_env: &[(String, String)], extra: &[&str]) -> Result<Self, String> {
        let dir = tempfile::tempdir().map_err(|e| format!("create tempdir: {e}"))?;
        let root = dir.path();

        // sshd is picky about permissions on its runtime dir tree.
        set_mode(root, 0o700)?;

        let host_key = root.join("ssh_host_ed25519_key");
        let user_key = root.join("id_ed25519");
        let authorized_keys = root.join("authorized_keys");
        let pid_file = root.join("sshd.pid");
        let config_path = root.join("sshd_config");

        keygen(&host_key, "ah-test-host")?;
        keygen(&user_key, "ah-test-user")?;

        // authorized_keys = the user public key. ssh-keygen writes the public
        // key beside the private key with a `.pub` suffix appended to the full
        // filename (e.g. `id_ed25519` -> `id_ed25519.pub`).
        let user_pub_path = PathBuf::from(format!("{}.pub", user_key.display()));
        let user_pub =
            std::fs::read(&user_pub_path).map_err(|e| format!("read user public key: {e}"))?;
        let mut authorized = user_pub;
        for line in extra {
            authorized.extend_from_slice(b"\n");
            authorized.extend_from_slice(line.trim().as_bytes());
        }
        authorized.extend_from_slice(b"\n");
        std::fs::write(&authorized_keys, &authorized)
            .map_err(|e| format!("write authorized_keys: {e}"))?;
        set_mode(&authorized_keys, 0o600)?;
        set_mode(&user_key, 0o600)?;
        set_mode(&host_key, 0o600)?;

        let username = whoami_username();
        let port = pick_free_port()?;

        // Concurrency + anti-throttle hardening. Each test opens and tears down
        // many ssh connections against this one sshd — a backgrounded
        // ControlMaster (`-N`), per-command-exec sessions, native-TUI agents —
        // and several of those disconnect before completing auth. OpenSSH 9.8+
        // ships `PerSourcePenalties` ON by default (noauth:1, crash:90, …),
        // which reads that pattern as abuse and starts refusing further
        // 127.0.0.1 connections mid-`kex_exchange_identification` — surfacing as
        // "ControlMaster failed to start: Connection closed/reset by 127.0.0.1"
        // and failing the whole remote-session/agent-matrix suite. The default
        // `MaxStartups 10:30:100` compounds it under load. This loopback test
        // sshd must not apply production abuse-mitigation to its own test
        // client, so disable the penalties and lift the startup caps.
        //
        // `PerSource*` keywords only exist on OpenSSH 9.8+, so feature-detect
        // them against the resolved sshd; older sshd (some Linux CI images)
        // would refuse to start on the unknown keyword. `MaxStartups`/
        // `MaxSessions`/`LoginGraceTime` are ancient and always safe.
        let mut hardening = String::from(
            "MaxStartups 256:100:512\n\
             MaxSessions 128\n\
             LoginGraceTime 0\n",
        );
        let penalties = "PerSourcePenalties no\nPerSourceMaxStartups none\n";
        if sshd_accepts_config(&sshd_binary(), &host_key, penalties) {
            hardening.push_str(penalties);
        }

        // The session environment, one `SetEnv` line with each assignment
        // double-quoted (sshd_config splits arguments on whitespace and honours
        // double quotes; it has no escape for a quote inside one).
        let mut set_env = String::new();
        if !session_env.is_empty() {
            let mut line = String::from("SetEnv");
            for (key, value) in session_env {
                let valid_key =
                    !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
                if !valid_key || value.chars().any(|c| c == '"' || c == '\\' || c.is_control()) {
                    return Err(format!(
                        "session env {key}={value:?} cannot be written as an sshd_config SetEnv"
                    ));
                }
                line.push_str(&format!(" \"{key}={value}\""));
            }
            line.push('\n');
            if !sshd_accepts_config(&sshd_binary(), &host_key, &line) {
                return Err(format!(
                    "{} does not accept SetEnv; cannot give the test sessions their environment",
                    sshd_binary().display()
                ));
            }
            set_env = line;
        }

        // A minimal, hermetic sshd config: loopback only, key auth only,
        // our own host key and authorized_keys, no system-wide files.
        let config = format!(
            "Port {port}\n\
             ListenAddress 127.0.0.1\n\
             HostKey {host_key}\n\
             PidFile {pid_file}\n\
             AuthorizedKeysFile {authorized_keys}\n\
             PasswordAuthentication no\n\
             KbdInteractiveAuthentication no\n\
             ChallengeResponseAuthentication no\n\
             PubkeyAuthentication yes\n\
             UsePAM no\n\
             StrictModes no\n\
             PrintMotd no\n\
             X11Forwarding no\n\
             AllowStreamLocalForwarding yes\n\
             AllowTcpForwarding yes\n\
             Subsystem sftp internal-sftp\n\
             {hardening}\
             {set_env}",
            host_key = host_key.display(),
            pid_file = pid_file.display(),
            authorized_keys = authorized_keys.display(),
        );
        std::fs::write(&config_path, config).map_err(|e| format!("write sshd_config: {e}"))?;

        // Start sshd in the foreground (-D) with our config, error logging to
        // stderr (-e). `-f` selects the config file.
        let child = sshd_command(&sshd_binary())
            .arg("-D")
            .arg("-e")
            .arg("-f")
            .arg(&config_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("spawn sshd ({}): {e}", sshd_binary().display()))?;

        let fixture = Self {
            child,
            port,
            username,
            user_key,
            host_key,
            _dir: dir,
        };

        fixture.wait_until_listening(Duration::from_secs(10))?;
        Ok(fixture)
    }

    /// Poll the loopback port until `sshd` accepts TCP connections (it prints a
    /// banner once listening), or fail after `timeout`.
    fn wait_until_listening(&self, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        let addr = format!("127.0.0.1:{}", self.port);
        loop {
            if std::net::TcpStream::connect(&addr).is_ok() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "sshd did not start listening on {addr} within {timeout:?}"
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The loopback port `sshd` is listening on.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// PID of the listening `sshd` process. Every session it serves runs in
    /// a process forked from it, on this host, so a test that must watch
    /// what its "remote" side does can root a process-tree walk here.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// The username key auth is configured for (the current user).
    pub fn username(&self) -> &str {
        &self.username
    }

    /// Path to the ephemeral private key that authenticates against this server.
    pub fn key_path(&self) -> &Path {
        &self.user_key
    }

    /// This server's host public key, as an OpenSSH public key line: what a
    /// client pins instead of disabling host-key checking.
    pub fn host_public_key(&self) -> Result<String, String> {
        let path = PathBuf::from(format!("{}.pub", self.host_key.display()));
        std::fs::read_to_string(&path)
            .map(|line| line.trim().to_string())
            .map_err(|e| format!("read host public key {}: {e}", path.display()))
    }

    /// A [`RemoteHost`] pointed at this server, using key-file auth.
    pub fn remote_host(&self) -> RemoteHost {
        RemoteHost::with_key_file(
            "127.0.0.1",
            &self.username,
            self.user_key.clone(),
            OperatingSystem::Linux,
        )
        .with_port(self.port)
    }

    /// An [`SshConfig`] suitable for talking to this fixture: host-key checking
    /// disabled (the host key is ephemeral) and short timeouts.
    pub fn ssh_config(&self) -> SshConfig {
        SshConfig::for_testing()
    }
}

impl Drop for LocalSshd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn keygen(key_path: &Path, comment: &str) -> Result<(), String> {
    let status = Command::new(ssh_keygen_binary())
        .arg("-t")
        .arg("ed25519")
        .arg("-N")
        .arg("")
        .arg("-C")
        .arg(comment)
        .arg("-f")
        .arg(key_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .reliable_output()
        .map_err(|e| format!("spawn ssh-keygen ({}): {e}", ssh_keygen_binary().display()))?;
    if !status.status.success() {
        return Err(format!(
            "ssh-keygen failed for {}: {}",
            key_path.display(),
            String::from_utf8_lossy(&status.stderr).trim()
        ));
    }
    Ok(())
}

fn pick_free_port() -> Result<u16, String> {
    // Bind to port 0 to let the OS allocate, then release it for sshd. There is
    // a small race window, but the dynamic range makes a collision unlikely.
    let listener =
        TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind ephemeral port: {e}"))?;
    let port = listener.local_addr().map_err(|e| format!("read local addr: {e}"))?.port();
    drop(listener);
    Ok(port)
}

fn whoami_username() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "unknown".to_string())
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let perms = std::fs::Permissions::from_mode(mode);
    std::fs::set_permissions(path, perms)
        .map_err(|e| format!("chmod {} to {:o}: {e}", path.display(), mode))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod sshd_command_tests {
    use super::*;

    /// The daemon under test is started marked as outside the session.
    #[test]
    fn the_sshd_command_carries_the_leave_session_marker() {
        let command = sshd_command(Path::new("/usr/sbin/sshd"));
        let marked = command
            .get_envs()
            .any(|(key, value)| key == LEAVE_SESSION_MARKER && value.is_some_and(|v| v == "1"));
        assert!(marked, "sshd must be started with {LEAVE_SESSION_MARKER}=1");
    }
}
