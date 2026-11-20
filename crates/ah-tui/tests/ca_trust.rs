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

#[tokio::test]
async fn scheduled_tasks_api_trusts_the_catalog_ca() {
    use ah_tui::scheduled_tasks::{RestScheduledTasksApi, ScheduledTasksApi};
    assert_trusts_catalog_ca("{}", |url| async move {
        let _ = RestScheduledTasksApi::new(url, None).list().await;
    })
    .await;
}

#[tokio::test]
async fn version_popup_probe_trusts_the_catalog_ca_of_each_hub() {
    assert_trusts_catalog_ca("{}", |url| async move {
        let _ = ah_tui::view_model::version_popup::probe_hub_version(&url).await;
    })
    .await;
}
