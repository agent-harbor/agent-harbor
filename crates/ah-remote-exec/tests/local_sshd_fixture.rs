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
//! @spec specs/Public/SSH-Remote-Sessions.md

#![cfg(all(unix, feature = "test-support"))]

use ah_remote_exec::test_support::LocalSshd;
use ah_remote_exec::{RemoteExecutor, SshRemoteExecutor};
use std::time::Duration;

/// The local sshd fixture starts on a dynamic port and accepts a connection
/// authenticated with the generated ephemeral key.
///
/// @tag ah-remote-exec ssh-remote-sessions m1 fixture layer2
/// @spec specs/Public/SSH-Remote-Sessions.md
#[tokio::test]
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
