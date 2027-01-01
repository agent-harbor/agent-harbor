// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A REST server under a third-party grant does not start, so none of its
//! tasks, scheduled tasks, forks or resumes can start a session under the
//! grant (`specs/Sandbox-Profiles.md` § "Third-party grants in this release";
//! `ah_config_types::third_party_launch`).
//!
//! The grant is the process's `AH_THIRD_PARTY_GRANT`, so this file holds one
//! test, which sets and removes it in its own process. The control first:
//! without the marker the same construction starts a server.

use std::sync::Arc;

use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use ah_rest_server::{Server, ServerConfig};

const MARKER: &str = "AH_THIRD_PARTY_GRANT";

const REFUSED_V1: &str = "third_party_launch_refused: third_party_native_minimal_v1: this \
                          release can't start a session under a third-party grant.";

/// The marker is changed only while no runtime, and so no other thread of
/// this test, exists.
#[test]
fn a_server_under_a_third_party_grant_does_not_start() {
    let runtime = || {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("a runtime")
    };
    // SAFETY: no runtime exists yet, and this file holds this one test.
    unsafe {
        std::env::remove_var(MARKER);
    }
    let control = runtime();
    control.block_on(async {
        let harness = RestHarness::start(Arc::new(TestTaskController::new())).await;
        drop(harness);
    });
    drop(control);

    let tmp = tempfile::tempdir().expect("tempdir");
    // SAFETY: the control's runtime is gone; no other thread exists.
    unsafe {
        std::env::set_var(MARKER, "1");
    }
    let refused = runtime().block_on(async {
        let constructed = Server::new(ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("a loopback address"),
            database_path: tmp.path().join("rest.sqlite").to_string_lossy().to_string(),
            recordings_dir: Some(tmp.path().join("recordings")),
            ..ServerConfig::default()
        })
        .await;
        match constructed {
            Ok(_) => "a server was constructed".to_string(),
            Err(error) => error.to_string(),
        }
    });
    assert!(
        refused.contains(REFUSED_V1),
        "the server refuses to start, naming the profile: {refused}"
    );
}
