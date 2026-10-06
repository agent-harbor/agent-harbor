// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M11 — headless usage-limit reset adapter, verified HERMETICALLY against the
//! M0 mock provider (`ah-cred-test-server`, spawned in-process on loopback).
//!
//! The adapter drives the mock's `usage_exhausted` toggle + `/api/reset`
//! endpoint: mint returns 429 while exhausted, the reset adapter triggers a
//! reset headlessly, and mint succeeds again afterward. No secrets, no network,
//! no real provider — the live Codex/ChatGPT trigger (CLI vs WebUI action) is
//! deferred discovery (D6) and slots behind the same `ResetAction` trait.

use ah_cred_test_server::{AppState, ServerConfig, serve};
use ah_credentials::reset::{HttpResetAdapter, ResetAction};
use std::net::SocketAddr;

async fn spawn_mock(config: ServerConfig) -> (String, tokio::task::JoinHandle<()>) {
    let state = AppState::new(config);
    let addr = SocketAddr::from(([127, 0, 0, 1], 0));
    let (local, handle) = serve(addr, state).await.expect("spawn mock provider");
    (format!("http://{local}"), handle)
}

/// The headless reset adapter clears a usage-exhausted account against the mock:
/// mint is 429 while exhausted, and succeeds after the adapter triggers a reset.
#[tokio::test]
async fn test_headless_reset_adapter_clears_usage_exhaustion_on_mock() {
    let (base, _handle) = spawn_mock(ServerConfig {
        usage_exhausted: true,
        ..Default::default()
    })
    .await;

    let client = reqwest::Client::new();

    // Precondition: while exhausted, the mock refuses to mint (429).
    let pre = client.post(format!("{base}/api/token")).send().await.expect("mint request");
    assert_eq!(
        pre.status().as_u16(),
        429,
        "mint must be rate-limited while usage is exhausted"
    );

    // The reset adapter triggers a reset headlessly.
    let adapter = HttpResetAdapter::new(&base).expect("build reset adapter");
    let outcome = adapter
        .trigger_reset("codex-work-1")
        .await
        .expect("headless reset must succeed against the mock");
    assert_eq!(
        outcome.reset_count, 1,
        "the mock reports exactly one reset performed"
    );

    // Postcondition: mint succeeds again after the reset cleared exhaustion.
    let post = client.post(format!("{base}/api/token")).send().await.expect("mint request");
    assert!(
        post.status().is_success(),
        "mint must succeed after the reset clears exhaustion, got {}",
        post.status().as_u16()
    );
}
