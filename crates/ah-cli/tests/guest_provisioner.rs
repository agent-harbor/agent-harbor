// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Batch K2c-1: every guest gets an SSH key minted for it alone, which opens
//! that guest and no other, and which is destroyed with the guest
//! (`specs/Executor-Enrollment.md` §3.1.1, D2). Each fake guest is a per-test
//! loopback `sshd` that authorizes exactly the key the provisioner minted.

#![cfg(unix)]

#[path = "common/failure_log.rs"]
mod failure_log;

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_cli::server::guest_sessions::provisioner::{
    FakeBootedSsh, FakeGuestBoot, FakeGuestProvisioner, GuestEndpoint, GuestHandle,
    GuestProvisioner as _, GuestSpec, StartingPoint, StartingPointImage, StartingPointLayer,
};
use ah_remote_exec::test_support::LocalSshd;
use failure_log::FailureLog;

#[derive(Default)]
struct SshdBoot {
    guests: Mutex<HashMap<String, LocalSshd>>,
}

impl FakeGuestBoot for SshdBoot {
    fn boot(&self, session_id: &str, authorized_key: &str) -> Result<FakeBootedSsh, String> {
        let sshd = LocalSshd::start_with_authorized_keys(&[authorized_key])?;
        let booted = FakeBootedSsh {
            host: "127.0.0.1".to_string(),
            port: sshd.port(),
            user: sshd.username().to_string(),
            host_public_key: sshd.host_public_key()?,
            program: None,
            runner_dirs: None,
        };
        self.guests.lock().unwrap().insert(session_id.to_string(), sshd);
        Ok(booted)
    }

    fn halt(&self, session_id: &str) {
        self.guests.lock().unwrap().remove(session_id);
    }
}

fn spec(provisioner: &FakeGuestProvisioner, session_id: &str) -> GuestSpec {
    GuestSpec {
        session_id: session_id.to_string(),
        starting_point: StartingPoint {
            image: StartingPointImage {
                layer: StartingPointLayer::AhBase,
                reference: String::new(),
            },
            workspace_path: provisioner.layout(session_id).workspaces().join("repo"),
            delta: None,
        },
        deadline_unix: i64::MAX,
    }
}

fn ssh(handle: &GuestHandle) -> &ah_cli::server::guest_sessions::provisioner::SshEndpoint {
    match &handle.endpoint {
        GuestEndpoint::Ssh(endpoint) => endpoint,
        other => panic!("expected an SSH guest, got {other:?}"),
    }
}

async fn runs_true(target: &ah_remote_exec::PinnedSshTarget) -> Option<i32> {
    target
        .exec_stdio(&["true"], b"", Duration::from_secs(30))
        .await
        .map(|output| output.exit_code)
        .unwrap_or(None)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guest_ssh_key_is_unique_per_guest_and_removed_at_teardown() {
    let mut log = FailureLog::new("guest-sessions", "ssh-key-per-guest");
    let guests_dir: PathBuf = tempfile::tempdir().expect("guests dir").keep();
    let boot = Arc::new(SshdBoot::default());
    let provisioner = FakeGuestProvisioner::local(&guests_dir, env!("CARGO_BIN_EXE_ah"))
        .with_ssh_boot(boot.clone());

    let a = provisioner.provision(&spec(&provisioner, "session-a")).await.expect("guest a");
    let b = provisioner.provision(&spec(&provisioner, "session-b")).await.expect("guest b");
    let (key_a, key_b) = (ssh(&a), ssh(&b));
    log.note(&format!("a={a:?}\nb={b:?}"));

    assert_ne!(key_a.identity_file, key_b.identity_file);
    let public = |endpoint: &ah_cli::server::guest_sessions::provisioner::SshEndpoint| {
        std::fs::read_to_string(format!("{}.pub", endpoint.identity_file.display())).expect("pub")
    };
    assert_ne!(public(key_a), public(key_b), "each guest has its own key");
    for endpoint in [key_a, key_b] {
        let mode = std::fs::metadata(&endpoint.identity_file).expect("key").permissions().mode();
        assert_eq!(mode & 0o077, 0, "the key is private to the daemon");
        let dir_mode = std::fs::metadata(endpoint.identity_file.parent().unwrap())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(dir_mode & 0o777, 0o700);
    }

    // Each key opens its own guest, pinned to that guest's host key.
    assert_eq!(
        runs_true(&key_a.target()).await,
        Some(0),
        "log: {}",
        log.path().display()
    );
    assert_eq!(
        runs_true(&key_b.target()).await,
        Some(0),
        "log: {}",
        log.path().display()
    );
    // Key A does not open guest B.
    let mut crossed = key_b.target();
    crossed.identity_file = key_a.identity_file.clone();
    crossed.control_path = None;
    assert_eq!(
        runs_true(&crossed).await,
        Some(255),
        "guest B refuses guest A's key; log: {}",
        log.path().display()
    );
    // Nor does guest B's host key pass for guest A's: the pin is per guest.
    let mut wrong_pin = key_a.target();
    wrong_pin.known_hosts_file = key_b.known_hosts_file.clone();
    wrong_pin.host_key_alias = key_b.host_key_alias.clone();
    wrong_pin.control_path = None;
    assert_eq!(
        runs_true(&wrong_pin).await,
        Some(255),
        "log: {}",
        log.path().display()
    );

    provisioner.teardown(&a).await.expect("teardown a");
    assert!(!key_a.identity_file.exists(), "the key dies with its guest");
    assert!(!a.guest_dir.exists(), "the guest's VM directory is gone");
    assert!(
        provisioner.teardown(&a).await.is_ok(),
        "teardown is idempotent"
    );
    assert_eq!(
        runs_true(&key_b.target()).await,
        Some(0),
        "guest B is untouched"
    );
    assert_eq!(provisioner.list().await.len(), 1);

    provisioner.teardown(&b).await.expect("teardown b");
    assert!(!key_b.identity_file.exists());
    let _ = std::fs::remove_dir_all(&guests_dir);
}
