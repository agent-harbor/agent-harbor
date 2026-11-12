// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Batch K2c-1: the host reaches a session's guest over SSH with a pinned host
//! key, no forwarding and a fixed argv, and the session bundle travels only on
//! the SSH session's standard input (`specs/Executor-Enrollment.md` §3.1.1,
//! D2). The "guest" is a per-test loopback `sshd`
//! (`ah_remote_exec::test_support::LocalSshd`).

#![cfg(unix)]

#[path = "common/failure_log.rs"]
mod failure_log;

use std::path::{Path, PathBuf};

use ah_cli::server::guest_sessions::transport::{GuestTransport as _, SshGuestTransport};
use ah_executor_control_proto::AgentCredentialEnv;
use ah_executor_control_proto::guest::{GUEST_PROTOCOL_VERSION, GuestReply, SessionBundle};
use ah_remote_exec::PinnedSshTarget;
use ah_remote_exec::test_support::LocalSshd;
use failure_log::FailureLog;

/// Every file below `dir` whose bytes contain `needle`.
fn files_containing(dir: &Path, needle: &[u8]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            found.extend(files_containing(&path, needle));
        } else if kind.is_file() {
            if let Ok(bytes) = std::fs::read(&path) {
                if bytes.windows(needle.len()).any(|window| window == needle) {
                    found.push(path);
                }
            }
        }
    }
    found
}

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "k2c-{name}-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guest_bundle_copy_leaves_no_host_staging_file() {
    let mut log = FailureLog::new("guest-sessions", "bundle-copy-no-host-staging");
    // The host's own temporary directory and state directory, fresh, so a
    // staging copy anywhere in them is found.
    let host_tmp = scratch("host-tmp");
    let host_state = scratch("host-state");
    std::env::set_var("TMPDIR", &host_tmp);
    let guest = scratch("guest");

    let sshd = LocalSshd::start().unwrap_or_else(|reason| panic!("local sshd: {reason}"));
    let known_hosts = host_state.join("known_hosts");
    ah_remote_exec::pinned::write_pinned_known_hosts(
        &known_hosts,
        "ah-guest-copy",
        &sshd.host_public_key().expect("host key"),
    )
    .expect("pin the guest's host key");
    let target = PinnedSshTarget {
        host: "127.0.0.1".to_string(),
        port: sshd.port(),
        user: sshd.username().to_string(),
        identity_file: sshd.key_path().to_path_buf(),
        known_hosts_file: known_hosts,
        host_key_alias: "ah-guest-copy".to_string(),
        control_path: Some(host_state.join("cm.sock")),
        connect_timeout: std::time::Duration::from_secs(10),
    };
    let argv: Vec<String> = target
        .argv(&["ah", "server", "guest-runner", "install-bundle"])
        .expect("argv")
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    log.note(&format!("ssh argv: {argv:?}"));
    for forbidden in [
        "-L",
        "-R",
        "-D",
        "-A",
        "-X",
        "-Y",
        "StrictHostKeyChecking=no",
    ] {
        assert!(
            !argv.iter().any(|arg| arg == forbidden),
            "{forbidden} in {argv:?}"
        );
    }
    assert!(argv.iter().any(|arg| arg == "ClearAllForwardings=yes"));

    // The guest's `ah`: this build's, through a wrapper that gives it the
    // shared libraries the test's environment does and confines its home to
    // the guest's directory (sshd starts the remote command with a clean
    // environment, the real account's home).
    let wrapper = guest.join("ah");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\n\
             export LD_LIBRARY_PATH='{}'\n\
             export HOME='{g}/home' XDG_DATA_HOME='{g}/data' XDG_STATE_HOME='{g}/state' \
             XDG_CONFIG_HOME='{g}/config' XDG_CACHE_HOME='{g}/cache' TMPDIR='{g}/tmp'\n\
             mkdir -p \"$HOME\" \"$TMPDIR\"\n\
             exec '{}' \"$@\"\n",
            std::env::var("LD_LIBRARY_PATH").unwrap_or_default(),
            env!("CARGO_BIN_EXE_ah"),
            g = guest.display()
        ),
    )
    .expect("wrapper");
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let transport = SshGuestTransport::new(target)
        .with_program(wrapper.display().to_string())
        .with_runner_dirs(
            guest.join("run").display().to_string(),
            guest.join("state").display().to_string(),
        );
    let token = format!("GUEST-SECRET-{}", uuid::Uuid::new_v4().simple());
    let bundle = SessionBundle {
        protocol: GUEST_PROTOCOL_VERSION,
        session_id: "copy-session".to_string(),
        deadline_unix: i64::MAX,
        server_url: None,
        recording_token: None,
        credential_env: vec![AgentCredentialEnv {
            name: "AH_SDK_TOKEN".to_string(),
            value: token.clone(),
        }],
        credential_files: Vec::new(),
        extras_bundle_base64: None,
    };
    let reply = transport.install_bundle(&bundle).await;
    log.note(&format!("install-bundle reply: {reply:?}"));
    transport.close().await;
    assert_eq!(reply, Ok(GuestReply::Ack), "log: {}", log.path().display());

    let in_guest = files_containing(&guest, token.as_bytes());
    assert_eq!(
        in_guest,
        vec![guest.join("run").join("bundle.json")],
        "the bundle reached the guest's runner root and nowhere else in the guest; log: {}",
        log.path().display()
    );
    for host_dir in [&host_tmp, &host_state] {
        let leaked = files_containing(host_dir, token.as_bytes());
        assert!(
            leaked.is_empty(),
            "the bundle was staged on the host: {leaked:?}; log: {}",
            log.path().display()
        );
    }
    drop(sshd);
    for dir in [host_tmp, host_state, guest] {
        let _ = std::fs::remove_dir_all(dir);
    }
}
