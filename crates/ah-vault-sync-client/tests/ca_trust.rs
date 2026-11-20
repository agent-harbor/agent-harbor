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
use ah_vault_sync_client::transport::VaultSyncTransport;

#[tokio::test]
async fn vault_sync_transport_trusts_the_catalog_ca() {
    assert_trusts_catalog_ca("{}", |url| async move {
        let transport = VaultSyncTransport::from_url(&url, "bearer").unwrap();
        let _ = transport.list_objects().await;
    })
    .await;
}

#[tokio::test]
async fn vault_invalidation_stream_trusts_the_catalog_ca() {
    use ah_vault_sync_client::sse::InvalidationStream;
    assert_trusts_catalog_ca("{}", |url| async move {
        let transport = VaultSyncTransport::from_url(&url, "bearer").unwrap();
        let mut stream = InvalidationStream::connect(&transport).unwrap();
        // The stream reconnects on its own; the first item or a short wait is
        // enough for the handshake to have been attempted.
        let _ = tokio::time::timeout(std::time::Duration::from_secs(3), stream.next()).await;
    })
    .await;
}
