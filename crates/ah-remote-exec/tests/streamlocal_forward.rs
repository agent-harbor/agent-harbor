// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M1 Layer-1 unit tests for the AF_UNIX `StreamLocalForward` helper.
//!
//! These tests assert the emitted `ssh` argv and the forward lifecycle
//! (open → live → teardown) **without any real SSH connection**. The argv is
//! checked against the pure builder; the lifecycle is driven with a fake `ssh`
//! binary (installed via the `AH_REMOTE_EXEC_SSH_BINARY` override the crate
//! already honours) that simply binds the requested local socket and blocks —
//! exactly what OpenSSH does when a forward goes live — so we exercise the real
//! `StreamLocalForward::open`/`close` code paths with no network.
//!
//! @tag ah-remote-exec ssh-remote-sessions m1 streamlocal layer1
//! @spec specs/Public/SSH-Remote-Sessions.md

#![cfg(unix)]

use ah_domain_types::OperatingSystem;
use ah_remote_exec::streamlocal::{StreamLocalForward, build_streamlocal_forward_argv};
use ah_remote_exec::{RemoteHost, SshConfig};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn key_host() -> RemoteHost {
    RemoteHost::with_key_file(
        "example.com",
        "admin",
        "/keys/id_ed25519",
        OperatingSystem::Linux,
    )
}

/// The forward helper emits the expected `ssh` StreamLocalForward argv: the
/// `-L <local>:<remote>` spec, ControlMaster reuse options, `-N`, the key-auth
/// flags, and the destination last — with no real SSH.
///
/// @tag ah-remote-exec ssh-remote-sessions m1 streamlocal layer1
/// @spec specs/Public/SSH-Remote-Sessions.md
#[test]
fn remote_streamlocal_forward_argv_unit() {
    let host = key_host().with_port(2022);
    let config = SshConfig::for_testing();
    let argv = build_streamlocal_forward_argv(
        &host,
        &config,
        Path::new("/tmp/ah/cm.sock"),
        Path::new("/tmp/ah/local-fs.sock"),
        Path::new("/run/ah/remote-fs.sock"),
    );
    let s: Vec<String> = argv.iter().map(|a| a.to_string_lossy().into_owned()).collect();

    // The StreamLocalForward spec.
    let l = s.iter().position(|x| x == "-L").expect("argv contains -L");
    assert_eq!(
        s[l + 1],
        "/tmp/ah/local-fs.sock:/run/ah/remote-fs.sock",
        "the -L spec must be local:remote AF_UNIX paths"
    );

    // Rides the existing ControlMaster, does not create a new master.
    assert!(
        s.iter().any(|x| x == "ControlPath=/tmp/ah/cm.sock"),
        "argv must reference the ControlMaster socket: {s:?}"
    );
    assert!(
        s.iter().any(|x| x == "ControlMaster=no"),
        "argv must set ControlMaster=no to reuse the master: {s:?}"
    );

    // No remote command (-N), non-default port (-p), batch mode, key auth.
    assert!(s.iter().any(|x| x == "-N"), "argv must contain -N: {s:?}");
    let p = s.iter().position(|x| x == "-p").expect("argv contains -p");
    assert_eq!(s[p + 1], "2022");
    assert!(s.iter().any(|x| x == "BatchMode=yes"), "{s:?}");
    let i = s.iter().position(|x| x == "-i").expect("argv contains -i");
    assert_eq!(s[i + 1], "/keys/id_ed25519");

    // Destination is the final argument.
    assert_eq!(s.last().unwrap(), "admin@example.com");
}

/// Drive the real `StreamLocalForward::open`/`close` lifecycle against a fake
/// `ssh` that binds the local socket (as OpenSSH does once a forward is live)
/// and blocks. Asserts: `open` waits for and reports the live local socket, and
/// `close` tears down the child + removes the local socket — no real SSH.
///
/// @tag ah-remote-exec ssh-remote-sessions m1 streamlocal layer1
/// @spec specs/Public/SSH-Remote-Sessions.md
#[tokio::test]
async fn remote_streamlocal_forward_lifecycle_unit() {
    let dir = tempfile::tempdir().unwrap();

    // A fake `ssh` that parses `-L <local>:<remote>` out of its args, binds the
    // local socket with a Python one-liner, and sleeps — mimicking OpenSSH's
    // observable behavior (local socket appears while the forward is live, and
    // disappears when the process is killed).
    let fake_ssh = dir.path().join("fake-ssh");
    std::fs::write(
        &fake_ssh,
        r#"#!/usr/bin/env bash
set -euo pipefail
local_remote=""
while [ "$#" -gt 0 ]; do
  if [ "$1" = "-L" ]; then
    shift
    local_remote="$1"
  fi
  shift || true
done
local_sock="${local_remote%%:*}"
rm -f "$local_sock"
# Bind the local AF_UNIX socket and hold it open until killed.
exec python3 -c '
import socket, sys, signal, time
p = sys.argv[1]
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.bind(p)
s.listen(1)
signal.signal(signal.SIGTERM, lambda *a: sys.exit(0))
while True:
    time.sleep(0.2)
' "$local_sock"
"#,
    )
    .unwrap();
    let mut perms = std::fs::metadata(&fake_ssh).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&fake_ssh, perms).unwrap();

    // SAFETY: single-threaded test setup; we restore by removing afterwards.
    unsafe {
        std::env::set_var("AH_REMOTE_EXEC_SSH_BINARY", &fake_ssh);
    }

    let host = key_host();
    // `open` polls for the local socket and returns the moment it appears, so
    // `connect_timeout` here only bounds a hang. It is raised well above the
    // shared testing default because the fixture has to launch twice over —
    // the bash wrapper, then the `python3` it execs — and a cold first launch
    // on macOS goes through a machine-wide validation service that can stall
    // for tens of seconds when anything else on the host is exec'ing heavily.
    // The ten-second default failed here with the fixture healthy and late.
    let config = SshConfig {
        connect_timeout: Duration::from_secs(90),
        ..SshConfig::for_testing()
    };
    let control_path = dir.path().join("cm.sock");
    std::fs::write(&control_path, b"").unwrap(); // control path just needs to exist for argv
    let local_sock = dir.path().join("local.sock");
    let remote_sock = PathBuf::from("/run/remote.sock");

    let mut forward =
        StreamLocalForward::open(&host, &config, &control_path, &local_sock, &remote_sock)
            .await
            .expect("forward should go live once the fake ssh binds the local socket");

    // The forward reports its live local socket and the socket exists.
    assert_eq!(forward.local_socket(), local_sock.as_path());
    assert!(
        local_sock.exists(),
        "local forward socket should exist while the forward is live"
    );

    // Teardown kills the child and removes the local socket.
    forward.close().await;
    let mut gone = false;
    for _ in 0..40 {
        if !local_sock.exists() {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(gone, "local forward socket should be removed after close()");

    unsafe {
        std::env::remove_var("AH_REMOTE_EXEC_SSH_BINARY");
    }
}
