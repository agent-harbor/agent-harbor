// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M1 test for the reusable local sshd fixture.
//!
//! This is a Layer-2 test that stands up a real throwaway `sshd` (provided by
//! the Nix dev shell) on a dynamic port with an ephemeral keypair, then proves
//! the generated key authenticates by running a command over the real SSH
//! executor. It is the foundation every loopback remote-session test builds on.
//!
//! @tag ah-remote-exec ssh-remote-sessions m1 fixture layer2
//! @spec specs/SSH-Remote-Sessions.md

#![cfg(all(unix, feature = "test-support"))]

use ah_process_output::ReliableOutput;
use ah_remote_exec::test_support::LocalSshd;
use ah_remote_exec::{RemoteExecutor, SshRemoteExecutor};
use serial_test::serial;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// The local sshd fixture starts on a dynamic port and accepts a connection
/// authenticated with the generated ephemeral key.
///
/// @tag ah-remote-exec ssh-remote-sessions m1 fixture layer2
/// @spec specs/SSH-Remote-Sessions.md
// Serial: `key_file_auth_is_not_exhausted_by_agent_keys` points the
// process-wide `SSH_AUTH_SOCK` at a crowded agent, and every `ssh` this test
// spawns inherits whatever that variable holds at spawn time.
#[tokio::test]
#[serial(ssh_auth_sock)]
async fn local_sshd_fixture_accepts_key_auth() {
    let sshd = match LocalSshd::start() {
        Ok(s) => s,
        Err(e) => panic!(
            "local sshd fixture failed to start (sshd/ssh-keygen must be on PATH in the dev shell): {e}"
        ),
    };

    assert!(sshd.port() > 0, "fixture must bind a real port");
    assert!(sshd.key_path().exists(), "ephemeral key must exist");

    let host = sshd.remote_host();
    let config = sshd.ssh_config();

    // Connect over the real SSH executor using the generated key and run a
    // command; success proves key auth works against the fixture.
    let executor = SshRemoteExecutor::without_control_master(host, config)
        .expect("create executor against fixture");

    let out = executor
        .exec("echo fixture-ok", Duration::from_secs(15))
        .await
        .expect("ssh exec against local fixture should succeed");

    assert!(out.is_success(), "command should succeed: {out:?}");
    assert_eq!(out.stdout_trimmed(), "fixture-ok");
}

/// Number of unrelated keys loaded into the private agent. sshd's default
/// `MaxAuthTries` is 6, so 8 offered-and-refused keys disconnect the client
/// before it ever reaches the fixture's key unless only that key is offered.
const UNRELATED_AGENT_KEYS: usize = 8;

/// A private `ssh-agent` bound to a socket in a temp dir, killed on drop.
struct PrivateAgent {
    child: Child,
    socket: PathBuf,
    _dir: tempfile::TempDir,
}

impl PrivateAgent {
    /// Starts `ssh-agent -D -a <socket>` and waits until the socket exists.
    fn start() -> Self {
        let dir = tempfile::tempdir().expect("agent temp dir");
        let socket = dir.path().join("agent.sock");
        let child = Command::new("ssh-agent")
            .arg("-D")
            .arg("-a")
            .arg(&socket)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn ssh-agent (must be on PATH)");
        let mut agent = Self {
            child,
            socket,
            _dir: dir,
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        while !agent.socket.exists() {
            if let Ok(Some(status)) = agent.child.try_wait() {
                panic!("ssh-agent exited before creating its socket: {status}");
            }
            assert!(Instant::now() < deadline, "ssh-agent socket never appeared");
            std::thread::sleep(Duration::from_millis(20));
        }
        agent
    }

    /// Generates a fresh, passphrase-less ed25519 key in `dir` and loads it.
    fn add_fresh_key(&self, dir: &Path, index: usize) {
        let key = dir.join(format!("unrelated_{index}"));
        let keygen = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C"])
            .arg(format!("unrelated-agent-key-{index}"))
            .arg("-f")
            .arg(&key)
            .stdin(Stdio::null())
            .reliable_output()
            .expect("spawn ssh-keygen");
        assert!(
            keygen.status.success(),
            "ssh-keygen failed: {}",
            String::from_utf8_lossy(&keygen.stderr)
        );
        let add = Command::new("ssh-add")
            .arg(&key)
            .env("SSH_AUTH_SOCK", &self.socket)
            .stdin(Stdio::null())
            .reliable_output()
            .expect("spawn ssh-add");
        assert!(
            add.status.success(),
            "ssh-add failed: {}",
            String::from_utf8_lossy(&add.stderr)
        );
    }
}

impl Drop for PrivateAgent {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Sets an environment variable for the guard's lifetime, restoring the
/// previous value (or its absence) on drop, so the change cannot leak into a
/// later test even when this one panics.
struct EnvVarGuard {
    key: &'static str,
    original: Option<OsString>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let original = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, original }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        match &self.original {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

/// REGRESSION: a key-file connection authenticates with its key even when the
/// user's ssh-agent holds more unrelated keys than sshd's `MaxAuthTries`.
///
/// Without `IdentitiesOnly=yes`, the ControlMaster's `ssh` offers every agent
/// key before the `-i` file, the fixture refuses each, and sshd disconnects
/// with "Too many authentication failures" before the fixture's key is tried.
/// This drives the real path (`SshRemoteExecutor::new` starts a
/// ControlMaster) against the hermetic `LocalSshd`.
///
/// Issue: issues/2026-11-18-a-key-file-ssh-controlmaster-offers-the-agents-keys-first-so-loopback-ssh-tests-hit-too-many-authentication-failures.org
///
/// @tag ah-remote-exec ssh-remote-sessions fixture layer2 auth regression
/// @spec specs/SSH-Remote-Sessions.md
#[tokio::test]
#[serial(ssh_auth_sock)]
async fn key_file_auth_is_not_exhausted_by_agent_keys() {
    let sshd = LocalSshd::start().unwrap_or_else(|e| {
        panic!("local sshd fixture failed to start (sshd/ssh-keygen must be on PATH): {e}")
    });

    let agent = PrivateAgent::start();
    let keys_dir = tempfile::tempdir().expect("unrelated keys temp dir");
    for index in 0..UNRELATED_AGENT_KEYS {
        agent.add_fresh_key(keys_dir.path(), index);
    }
    let _sock = EnvVarGuard::set("SSH_AUTH_SOCK", &agent.socket);

    let host = sshd.remote_host();
    let mut config = sshd.ssh_config();
    config.use_control_master = true;

    let executor = SshRemoteExecutor::new(host, config)
        .await
        .expect("key-file ControlMaster must authenticate despite a crowded agent");

    let out = executor
        .exec("echo ok", Duration::from_secs(15))
        .await
        .expect("ssh exec over the ControlMaster should succeed");

    assert!(out.is_success(), "command should succeed: {out:?}");
    assert_eq!(out.stdout_trimmed(), "ok");
}
