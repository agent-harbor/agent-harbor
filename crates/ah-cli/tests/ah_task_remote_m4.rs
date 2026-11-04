// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M4 verification: `ah task --remote` integration (Linux vertical slice).
//!
//! These tests prove the M4 wiring: the `ah-cli` `--remote*` flag resolver maps
//! to an `ah-remote-exec` `RemoteHost`/`AuthMethod`, drives the M1
//! `RemoteSession` orchestrator over **real `ssh localhost`** (the
//! `ah_remote_exec::test_support::LocalSshd` fixture), and produces the agent
//! env that points the interpose shims at the forwarded daemon sockets. The
//! command-exec leg is then exercised end-to-end through the *forwarded*
//! command-exec socket using the same passthrough recorder the agent uses,
//! asserting the recording and the final remote filesystem state.
//!
//! Covered M4 verification tests:
//!   * `ah_task_remote_end_to_end_linux`
//!   * `ah_task_remote_auth_methods`
//!   * `ah_task_without_remote_unchanged`
//!
//! Lowest-meaningful-layer unit coverage of the resolver + env wiring lives in
//! `ah_cli::remote`'s `#[cfg(test)]` module (run under `just test-rust-package
//! ah-cli`); this file is the higher-layer loopback proof.
//!
//! @tag ah-cli ssh-remote-sessions m4 loopback layer2
//! @spec specs/SSH-Remote-Sessions.md

#![cfg(unix)]

#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ah_cli::remote::{
    RemoteConfigDefaults, RemoteTaskArgs, find_remote_session_daemon, remote_agent_env,
    resolve_remote_target,
};
use ah_recorder::passthrough_recorder::{PassthroughRecorder, PassthroughRecorderConfig};
use ah_remote_exec::test_support::LocalSshd;
use ah_remote_exec::{AuthMethod, RemoteExecutor, SshRemoteExecutor};
use ah_remote_session::{RemoteSession, RemoteSessionConfig, ServerMode};
use tokio::net::UnixStream;

/// Point AF_UNIX socket paths (ControlMaster + forwards) at a short base so they
/// stay under the ~104-byte sun_path cap even when the harness sets a long
/// `TMPDIR`. Mirrors the M1 loopback suite.
fn use_short_socket_tmpdir() {
    // SAFETY: each test binary runs as its own process under nextest; setting an
    // env var here does not race other tests.
    unsafe {
        std::env::set_var("TMPDIR", "/tmp");
    }
}

fn require_daemon() -> PathBuf {
    find_remote_session_daemon().unwrap_or_else(|| {
        panic!(
            "ah-remote-session-daemon binary not found in target/{{debug,release}}/. \
             It is a dev-dependency of ah-cli and is built by the test harness; \
             set AH_REMOTE_SESSION_DAEMON_BIN to override."
        )
    })
}

/// Build the `--remote*` flags a caller would pass for this fixture, then run
/// them through the real resolver so the produced `RemoteHost` is exactly what
/// `ah task --remote --remote-key …` yields. The fixture's test SshConfig
/// (host-key checking disabled for the ephemeral key) is used for the transport.
fn resolve_host_for_fixture(sshd: &LocalSshd) -> ah_remote_exec::RemoteHost {
    let target = format!("{}@127.0.0.1:{}", sshd.username(), sshd.port());
    let args = RemoteTaskArgs {
        remote: Some(target),
        remote_key: Some(sshd.key_path().to_path_buf()),
        ..Default::default()
    };
    let resolved = resolve_remote_target(&args, &RemoteConfigDefaults::default(), None)
        .expect("resolve remote target")
        .expect("a remote target is present");
    // The resolver must produce key-file auth against the fixture key.
    assert_eq!(
        resolved.host.auth,
        AuthMethod::key_file(sshd.key_path().to_path_buf()),
        "resolver must map --remote-key to KeyFile auth"
    );
    assert_eq!(resolved.host.port, sshd.port());
    resolved.host
}

/// Open a `RemoteSession` for the fixture host, using the fixture's
/// host-key-relaxed SshConfig (the daemon binary is the real M0 artifact).
///
/// M10 flipped the `ah task --remote` default to [`ServerMode::InPlace`] (the
/// spec default, SSH-Remote-Sessions §1.3): `ah task --remote` is now an alias
/// for `ah ssh`, which runs in-place/no-sandbox by default. In-place mode acts
/// directly on the real remote filesystem (no overlay, no shim deploy), which is
/// exactly what these end-to-end assertions check (the file the remote command
/// writes must persist on the real remote disk and be readable back over SSH).
async fn open_session(sshd: &LocalSshd, host: ah_remote_exec::RemoteHost) -> RemoteSession {
    RemoteSession::open(RemoteSessionConfig {
        host,
        ssh_config: sshd.ssh_config(),
        daemon_binary: require_daemon(),
        fs_shim_binary: None,
        // Bound cleanup if the integration test aborts before explicit close.
        idle_timeout_secs: Some(30),
        mode: ServerMode::InPlace,
        workdir: None,
        provision_source: Default::default(),
        command_exec_nonce: None,
    })
    .await
    .expect("open remote session over loopback ssh")
}

/// Run a command through the *forwarded* command-exec socket using the same
/// passthrough recorder the agent uses in remote mode (the M3 selection hook
/// that `remote_agent_env` sets via `AH_REMOTE_COMMAND_EXEC_SOCKET`). Returns
/// the exit code and captured session output.
async fn run_command_over_forward(
    command_exec_socket: &std::path::Path,
    command: &str,
    args: Vec<String>,
    out_file: Option<PathBuf>,
) -> (Option<u32>, Vec<u8>) {
    let output_buffer = Arc::new(std::sync::Mutex::new(Vec::new()));
    let config = PassthroughRecorderConfig {
        command: command.to_string(),
        args,
        pty_cols: 80,
        pty_rows: 24,
        out_file,
        session_socket_grace_period_ms: 0,
        output_buffer: Some(Arc::clone(&output_buffer)),
        ..Default::default()
    };
    let stream = UnixStream::connect(command_exec_socket)
        .await
        .expect("connect to forwarded command-exec socket");
    let mut recorder = PassthroughRecorder::from_remote_command_exec(stream, config)
        .await
        .expect("start remote passthrough recorder against forwarded socket");
    let result = recorder.run().await.expect("run remote recorder");
    let bytes = output_buffer.lock().unwrap().clone();
    (result.exit_status.code, bytes)
}

/// `ah_task_remote_end_to_end_linux`: a scripted "agent" command runs through
/// the resolved `--remote` session against `ssh localhost`, edits a file and
/// runs a command remotely; the recording (.ahr) contains the command output
/// and the final remote filesystem state reflects the edit.
///
/// @tag ah-cli ssh-remote-sessions m4 loopback layer2
/// @spec specs/SSH-Remote-Sessions.md
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn ah_task_remote_end_to_end_linux() {
    let _env = env_snapshot::EnvSnapshot::take();
    use_short_socket_tmpdir();
    let sshd = LocalSshd::start().expect("local sshd fixture");

    // Resolve the host exactly as `ah task --remote --remote-key …` would.
    let host = resolve_host_for_fixture(&sshd);

    // Open the session (deploy daemon → launch → forward both sockets).
    let mut session = open_session(&sshd, host).await;

    // The agent env must wire both shims at the *forwarded* sockets.
    let shim = PathBuf::from("/lib/libagentharborfs_interpose_shim.so"); // placeholder path; only its presence matters for the env shape
    // Sourced from the single `CommandRedirect` decision, exactly as
    // `ah task --remote` builds it in `open_remote_session_and_env`.
    let redirect = ah_running_agent::CommandRedirect::Remote {
        command_exec_socket: session.local_command_exec_socket().to_path_buf(),
        exec_nonce: None,
    };
    let env = remote_agent_env(session.local_fs_socket(), &redirect, Some(&shim));
    assert!(
        env.iter().any(|(k, v)| k == "AH_REMOTE_COMMAND_EXEC_SOCKET"
            && v == session.local_command_exec_socket().to_string_lossy().as_ref()),
        "env must point the recorder at the forwarded command-exec socket"
    );
    assert!(
        env.iter().any(|(k, v)| k == "AGENTHARBORFS_INTERPOSE_REMOTE" && v == "1"),
        "env must select FD-less remote AgentHarborFS mode"
    );

    // A unique remote file the scripted command writes (in /tmp on the remote,
    // which the fixture's user can write). We assert it lands remote-side.
    let marker = format!("/tmp/ah-m4-e2e-{}.txt", std::process::id());
    let payload = "m4-remote-edit";
    let script = format!("printf '%s' '{payload}' > '{marker}'; cat '{marker}'; echo; echo DONE");

    let tmp = tempfile::tempdir().expect("tempdir");
    let ahr = tmp.path().join("remote.ahr");

    let local_cmd_socket = session.local_command_exec_socket().to_path_buf();
    let (code, out) = run_command_over_forward(
        &local_cmd_socket,
        "/bin/sh",
        vec!["-c".to_string(), script.clone()],
        Some(ahr.clone()),
    )
    .await;

    assert_eq!(code, Some(0), "scripted remote command should exit 0");
    let out_str = String::from_utf8_lossy(&out);
    assert!(
        out_str.contains(payload) && out_str.contains("DONE"),
        "session output must show the command's stdout; got:\n{out_str}"
    );

    // The recording captured the command output.
    let mut reader = ah_recorder::AhrReader::new(&ahr).expect("open ahr");
    let events = reader.read_all_events().expect("read ahr events");
    let saw_payload = events.iter().any(|e| match e {
        ah_recorder::AhrEvent::Data { data, .. } => {
            data.windows(payload.len()).any(|w| w == payload.as_bytes())
        }
        _ => false,
    });
    assert!(
        saw_payload,
        "the .ahr recording must contain the command output"
    );

    // Final remote filesystem state reflects the edit (read it back over SSH).
    let probe = SshRemoteExecutor::new(sshd.remote_host(), sshd.ssh_config())
        .await
        .expect("probe executor");
    let read_back = probe
        .exec(&format!("cat '{marker}'"), Duration::from_secs(15))
        .await
        .expect("read marker file back over ssh");
    assert_eq!(
        read_back.stdout_trimmed(),
        payload,
        "the file edited by the remote command must persist on the remote host"
    );

    // Cleanup the remote marker and tear the session down.
    let _ = probe.exec(&format!("rm -f '{marker}'"), Duration::from_secs(15)).await;
    session.close().await.expect("close session");
}

/// `ah_task_remote_auth_methods`: key-file, agent, and password auth each
/// resolve to the right `AuthMethod`; key-file auth additionally establishes a
/// *working* remote session against the loopback fixture (the only method the
/// fixture provisions). The agent/password legs are proven at the resolver layer
/// (the loopback sshd only accepts the ephemeral key), keeping the test honest.
///
/// @tag ah-cli ssh-remote-sessions m4 loopback layer2
/// @spec specs/SSH-Remote-Sessions.md
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn ah_task_remote_auth_methods() {
    let _env = env_snapshot::EnvSnapshot::take();
    use_short_socket_tmpdir();

    // Resolver leg: agent auth.
    let agent_args = RemoteTaskArgs {
        remote: Some("u@h".into()),
        remote_agent: true,
        ..Default::default()
    };
    let agent_host = resolve_remote_target(&agent_args, &RemoteConfigDefaults::default(), None)
        .unwrap()
        .unwrap()
        .host;
    assert_eq!(agent_host.auth, AuthMethod::agent());

    // Resolver leg: password auth (secret from env, never argv).
    let pw_args = RemoteTaskArgs {
        remote: Some("u@h".into()),
        remote_password: true,
        ..Default::default()
    };
    assert!(
        resolve_remote_target(&pw_args, &RemoteConfigDefaults::default(), None).is_err(),
        "password auth without a password must error"
    );
    let pw_host = resolve_remote_target(
        &pw_args,
        &RemoteConfigDefaults::default(),
        Some("pw".into()),
    )
    .unwrap()
    .unwrap()
    .host;
    assert_eq!(pw_host.auth, AuthMethod::password("pw"));

    // Loopback leg: key-file auth establishes a working session end-to-end.
    let sshd = LocalSshd::start().expect("local sshd fixture");
    let host = resolve_host_for_fixture(&sshd);
    assert!(matches!(host.auth, AuthMethod::KeyFile { .. }));
    let mut session = open_session(&sshd, host).await;

    // Prove the session is live: a trivial command runs over the forwarded
    // command-exec socket and exits 0.
    let (code, _out) = run_command_over_forward(
        session.local_command_exec_socket(),
        "/bin/sh",
        vec!["-c".to_string(), "exit 0".to_string()],
        None,
    )
    .await;
    assert_eq!(
        code,
        Some(0),
        "key-file auth must establish a working remote session"
    );

    session.close().await.expect("close session");
}

/// `ah_task_without_remote_unchanged`: with no `--remote` flag and no config
/// default, the resolver returns `None` — the launcher takes the unchanged local
/// path with no remote env and no session. This is the focused assertion on the
/// resolver that gates the remote wiring in `ah task`.
///
/// @tag ah-cli ssh-remote-sessions m4
/// @spec specs/SSH-Remote-Sessions.md
#[test]
#[serial_test::parallel(env)]
fn ah_task_without_remote_unchanged() {
    let args = RemoteTaskArgs::default();
    let resolved = resolve_remote_target(&args, &RemoteConfigDefaults::default(), None).unwrap();
    assert!(
        resolved.is_none(),
        "omitting --remote must leave the local task path unchanged (no remote target)"
    );

    // And an empty config `[remote]` table likewise yields no target.
    let empty_json = serde_json::json!({});
    let defaults = RemoteConfigDefaults::from_config_json(&empty_json);
    assert!(
        resolve_remote_target(&args, &defaults, None).unwrap().is_none(),
        "an absent [remote] config table must not switch the task into remote mode"
    );
}
