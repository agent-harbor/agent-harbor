// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live-wiring test for the daemon's background credential-sync driver
//! (milestone M14).
//!
//! Defect-fix coverage: the reusable `run_interval` driver
//! (`ah_server::vault_sync::spawn_periodic_sync`) is now wired into the LIVE
//! daemon startup path via [`ah_cli::daemon::vault_sync_startup`], which
//! [`crate::daemon::runtime::run_unified_server`] calls at startup. These tests
//! assert the daemon startup path:
//!
//! - starts the driver when a platform session + initialized vault are present
//!   (`test_daemon_startup_starts_periodic_sync_when_logged_in`), and
//! - does NOT start it when either is absent
//!   (`test_daemon_startup_skips_periodic_sync_when_not_logged_in`).
//!
//! Exactly as the `ah-daemon` `periodic_sync` unit test does, the started-case
//! assertion uses an INJECTED fake pass + tokio paused/virtual time, so it is
//! deterministic with no wall-clock flakiness and no live HTTP server. The fake
//! pass is swapped in via the same [`spawn_vault_background_sync`] entry point
//! the production path uses (production supplies `production_sync_pass`); the
//! gate that decides start/skip ([`vault_sync_gate`] / [`start_if_enrolled`]) is
//! the exact production code the live runtime invokes.

#![allow(clippy::disallowed_methods)] // Test prints diagnostics.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ah_cli::daemon::vault_sync_startup::{
    SyncCredential, SyncTarget, spawn_vault_background_sync, start_if_enrolled, vault_sync_gate,
};
use ah_cli::login::session::{SessionEntry, SessionStore};
use ah_vault::Vault;
use tempfile::TempDir;

const SERVER: &str = "https://platform.example";
const PASSPHRASE: &str = "correct-horse-battery-staple";

/// Build an isolated credentials dir; optionally create the vault and/or write a
/// platform session for `SERVER`, mirroring an enrolled + logged-in host.
fn make_host(with_vault: bool, with_session: bool) -> (TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let creds = dir.path().join("credentials");
    if with_vault {
        let mut vault = Vault::open(&creds);
        vault.create_first_device(PASSPHRASE, "test-device").expect("create vault");
    }
    if with_session {
        let mut store = SessionStore::default();
        store.upsert(SessionEntry {
            server: SERVER.to_string(),
            access_token: "bearer-token".to_string(),
            refresh_token: "refresh-token".to_string(),
            access_token_expires_at: None,
            device_name: Some("test-device".to_string()),
            kind: None,
        });
        store.save(&SessionStore::path_in(&creds)).expect("write session");
    }
    (dir, creds)
}

/// The live daemon startup path starts periodic sync when a session + vault are
/// present. We assert (a) the production gate the runtime calls passes, and
/// (b) the production spawn entry point then runs the pass on its interval and
/// stops cleanly on shutdown — using a fake pass + virtual time so the timing is
/// deterministic.
#[tokio::test(start_paused = true)]
async fn test_daemon_startup_starts_periodic_sync_when_logged_in() {
    let (_dir, creds) = make_host(/* vault */ true, /* session */ true);

    // The exact gate `run_unified_server` -> `start_if_enrolled` evaluates must
    // pass for an enrolled, logged-in host.
    let binding = vault_sync_gate(&creds, &SyncTarget::new(SERVER, None))
        .expect("live daemon gate must start sync for an enrolled, logged-in host");
    assert_eq!(binding.server, SERVER);
    assert_eq!(
        binding.credential,
        SyncCredential::Session("bearer-token".to_string())
    );

    // Drive the SAME spawn entry point the live path uses, but inject a fake
    // counting pass in place of `production_sync_pass` (which would require a
    // live platform HTTP server). Under paused time the interval is exact.
    let counter = Arc::new(AtomicUsize::new(0));
    let c = counter.clone();
    let handle = spawn_vault_background_sync(binding, Duration::from_secs(30), move |_binding| {
        let c = c.clone();
        move || {
            let c = c.clone();
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        }
    });

    // The first tick fires immediately on start.
    tokio::task::yield_now().await;
    assert!(
        counter.load(Ordering::SeqCst) >= 1,
        "an immediate sync pass should run on daemon startup"
    );

    // Advance virtual time by several intervals; each tick runs another pass.
    for _ in 0..4 {
        tokio::time::advance(Duration::from_secs(30)).await;
        tokio::task::yield_now().await;
    }

    let reported = handle.shutdown().await;
    let final_count = counter.load(Ordering::SeqCst);
    assert_eq!(
        reported, final_count,
        "reported passes must match invocations"
    );
    assert!(
        reported >= 3,
        "expected several passes over the advanced intervals, got {reported}"
    );

    // After shutdown the driver halts: advancing time runs no further passes.
    for _ in 0..3 {
        tokio::time::advance(Duration::from_secs(30)).await;
        tokio::task::yield_now().await;
    }
    assert_eq!(
        counter.load(Ordering::SeqCst),
        final_count,
        "no further passes may run after daemon shutdown"
    );
}

/// The live daemon startup path does NOT start periodic sync when the host is
/// not enrolled and/or not logged in. We assert the production entry point
/// (`start_if_enrolled`, which the runtime calls) returns `None` — never an
/// error — for each missing precondition.
#[test]
fn test_daemon_startup_skips_periodic_sync_when_not_logged_in() {
    // No vault, no session.
    let (_d0, creds0) = make_host(false, false);
    assert!(
        start_if_enrolled(&creds0, &SyncTarget::new(SERVER, None)).is_none(),
        "no vault + no session must not start the driver"
    );

    // Vault but no session (logged out).
    let (_d1, creds1) = make_host(true, false);
    assert!(
        start_if_enrolled(&creds1, &SyncTarget::new(SERVER, None)).is_none(),
        "an enrolled-but-logged-out host must not start the driver"
    );

    // Session but no vault (not enrolled).
    let (_d2, creds2) = make_host(false, true);
    assert!(
        start_if_enrolled(&creds2, &SyncTarget::new(SERVER, None)).is_none(),
        "a logged-in-but-unenrolled host must not start the driver"
    );

    // Session present, but for a DIFFERENT server than the daemon's.
    let (_d3, creds3) = make_host(true, true);
    assert!(
        start_if_enrolled(&creds3, &SyncTarget::new("https://other.example", None)).is_none(),
        "a session for a different server must not start the driver"
    );
}

/// Self-Hosted-Fleet.md § 3.6.2: a vault device whose only credential for the
/// daemon's server is the `[servers.<name>]` catalog entry's API key — a
/// self-hosted single-user `ah server`, which issues no `ah login` session —
/// starts background sync through the same production entry point, and the
/// pass presents the API key. The server is a closed loopback port, so the
/// pass's request fails at once (logged) without reaching any real host.
#[tokio::test]
async fn test_daemon_startup_starts_periodic_sync_with_an_api_key() {
    const CLOSED: &str = "http://127.0.0.1:9";
    let (_dir, creds) = make_host(/* vault */ true, /* session */ false);
    let target = SyncTarget::new(CLOSED, Some("hub-api-key".to_string()));

    let binding = vault_sync_gate(&creds, &target).expect("an API key must start sync");
    assert_eq!(
        binding.credential,
        SyncCredential::ApiKey("hub-api-key".to_string())
    );

    let handle = start_if_enrolled(&creds, &target)
        .expect("the daemon entry point must start sync for an API-key server");
    handle.shutdown().await;

    // The same device without the key (and without a session) does not.
    assert!(start_if_enrolled(&creds, &SyncTarget::new(CLOSED, None)).is_none());
}
