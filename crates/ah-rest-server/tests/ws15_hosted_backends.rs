// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Sharing **M11 (WS15)** — outer-repo wiring test.
//!
//! Asserts the two ends of the open-core seam:
//!
//!   1. The OSS default: a freshly-built `AppState` has NO metering / enforced-SSO
//!      backend installed (`share_meter` / `grantee_sso_gate` are `None`), so a
//!      pure-OSS server does no per-seat metering and gates no grantee login.
//!   2. The hosted install: `install_share_backends`, given the commercial
//!      `ShareBackends` the hosted-boot path builds on a `HostedCell`, populates
//!      BOTH seams — the exact wiring `Server::with_state` performs on the
//!      real-hosted branch.
//!
//! Construction-only: `ShareBackends::new` / `install_share_backends` move `Arc`s
//! and never touch the database, so an in-memory SQLite pool is sufficient (the
//! backends' own queries are exercised by the platform crate's own tests).

use std::sync::atomic::{AtomicU64, Ordering};

use ah_platform_api::hosted_cell::ShareBackends;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::hosted_share_backends::install_share_backends;

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_session_sharing_ws15_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

#[tokio::test(flavor = "multi_thread")]
async fn hosted_boot_installs_the_commercial_share_backends() {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let mut state = DefaultServerDependencies::new(config).await.expect("deps").into_state();

    // OSS default: no backends installed until a hosted boot installs them.
    assert!(
        state.share_meter.is_none(),
        "OSS default must leave the metering seam inert (share_meter == None)",
    );
    assert!(
        state.grantee_sso_gate.is_none(),
        "OSS default must leave the enforced-SSO seam inert (grantee_sso_gate == None)",
    );

    // The hosted-boot path builds `ShareBackends` over the (real-hosted) serving
    // pool; here we build them over the server's own pool since the install only
    // moves the Arcs. This mirrors `Server::with_state`'s real-hosted branch.
    let backends = ShareBackends::new(
        state.db.pool().clone(),
        ah_platform_api::test_support::org_context_signer_for_tests(),
    );
    install_share_backends(&mut state, &backends);

    assert!(
        state.share_meter.is_some(),
        "hosted install must populate the metering seam (share_meter == Some)",
    );
    assert!(
        state.grantee_sso_gate.is_some(),
        "hosted install must populate the enforced-SSO seam (grantee_sso_gate == Some)",
    );
}
