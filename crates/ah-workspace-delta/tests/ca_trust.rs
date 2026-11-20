// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M2 item 0: this crate's client of a configured server trusts that
//! server's catalog `ca_cert_file` through `ah_rest_client::trust`.
//!
//! No mock: each test starts a real HTTPS server behind a throwaway CA
//! (`ah_rest_client::trust::test_tls`) and calls the production client with its
//! address. `assert_trusts_catalog_ca` asserts the TLS handshake is refused
//! before the CA is registered, completes after, and stays refused for a second
//! server with another root. The canned answer is not what the client expects:
//! only the trust decision is under test.

use ah_rest_client::trust::test_tls::assert_trusts_catalog_ca;
use ah_workspace_delta::{WorkspaceDelta, apply_delta_remote};

#[tokio::test]
async fn remote_delta_apply_trusts_the_catalog_ca() {
    assert_trusts_catalog_ca("{}", |url| async move {
        let delta = WorkspaceDelta {
            ancestor_commit: "a".into(),
            head_commit: "b".into(),
            committed_patch: None,
            staged_patch: None,
            unstaged_patch: None,
            untracked_files: Vec::new(),
            binary_files: Vec::new(),
        };
        let _ = apply_delta_remote(&url, "/work", &delta).await;
    })
    .await;
}
