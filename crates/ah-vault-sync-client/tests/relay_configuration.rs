// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The configured relay vault that keys the relay floors
//! (`specs/Credential-Threat-Model.md` control 8, threat T6), through the
//! **real** [`VaultSyncClient`]:
//!
//! - Only a configuration change (another server, or another configured vault
//!   on it) starts fresh floors, and its first pass reports it
//!   ([`SyncReport::fresh_relay`]); the floors of the relay vault left behind
//!   apply again on the way back, without a report.
//! - A token naming another identity than the one recorded for the configured
//!   relay vault refuses the pass, a dry run included, with
//!   [`SyncError::RelayIdentityChanged`]: the changed claims, and the alerts
//!   the relay's listing raised against the kept floors. The user accepts a
//!   legitimate change explicitly ([`VaultSyncClient::accept_relay_identity`]),
//!   and the floors still apply after it.
//!
//! # Mocks
//!
//! - **Vault relay**: the in-process blind object store of [`common`] (its
//!   module docs give the justification).

#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

mod common;

use ah_vault_sync_client::{
    IdentityChange, SyncDirection, SyncError, VaultSyncClient, VaultSyncTransport,
};

use common::*;

/// A configuration change, and only that, starts fresh floors: another
/// configured server, or another configured vault on the same server (named
/// by [`VaultSyncClient::with_configured_vault`], or by the tenant the
/// transport is configured to send). Its floors start empty, its first pass
/// reports it and later passes do not, and the floors of the relay vault left
/// behind are kept: back there, they refuse a rollback, and the return is no
/// configuration change to report.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_configuration_change_starts_fresh_floors_and_is_reported() {
    let log = TestLog::new("a_configuration_change_starts_fresh_floors_and_is_reported");
    for change in ["server", "vault", "tenant"] {
        let (url_a, relay_a) = start_relay().await;
        let (url_b, _relay_b) = start_relay().await;
        let (mut device, first) = acknowledged_at_two_as(&url_a, &relay_a, ORG_A_USER_1).await;
        let original = device.client.relay_identity().clone();

        device.client = match change {
            "server" => client_with_token(&url_b, ORG_A_USER_1),
            "vault" => client_with_token(&url_a, ORG_A_USER_1).with_configured_vault("vault-2"),
            _ => VaultSyncClient::new(
                VaultSyncTransport::from_url(&url_a, ORG_A_USER_1)
                    .expect("transport")
                    .with_tenant_id("org-c"),
            ),
        };
        let changed = device.client.relay_identity().clone();
        assert_ne!(
            changed, original,
            "another configured relay vault ({change})"
        );
        assert!(
            device.client.acknowledged_floors(&device.vault).expect("floors").is_empty(),
            "fresh floors ({change})"
        );
        let report = device.sync(SyncDirection::Pull).await;
        log.line(format!("{change}, first pass: {report:?}"));
        let report = report.expect("a pass after a configuration change");
        assert_eq!(
            report.fresh_relay.as_ref(),
            Some(&changed),
            "reported ({change})"
        );
        assert!(report.relay_integrity.is_empty(), "{report:?}");
        let again = device.sync(SyncDirection::Pull).await;
        log.line(format!("{change}, second pass: {again:?}"));
        assert_eq!(
            again.expect("a second pass").fresh_relay,
            None,
            "reported once ({change})"
        );

        relay_a.set(&object(), 1, &first);
        device.client = client_with_token(&url_a, ORG_A_USER_1);
        assert_eq!(device.client.relay_identity(), &original);
        let back = device.sync(SyncDirection::Pull).await;
        log.line(format!("{change}, back: {back:?}"));
        let back = alerted(back);
        assert_eq!(
            back.relay_integrity,
            vec![rollback(2, 1)],
            "the floors left behind apply ({change})"
        );
        assert_eq!(
            back.fresh_relay, None,
            "a return is not reported ({change})"
        );
    }
}

/// A token naming another identity than the one recorded for the configured
/// relay vault refuses the pass, and the dry run that previews it, with the
/// changed claim and the alerts the relay's listing raised against the kept
/// floors. Accepting the identity is an explicit user action; after it the
/// pass runs, and the floors still refuse the rollback.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_identity_change_is_refused_until_the_user_accepts_it() {
    let log = TestLog::new("an_identity_change_is_refused_until_the_user_accepts_it");
    let (url, relay) = start_relay().await;
    let (mut device, first) = acknowledged_at_two_as(&url, &relay, ORG_A_USER_1).await;
    relay.set(&object(), 1, &first);
    device.client = client_with_token(&url, ORG_B_USER_1);
    let configured = device.client.relay_identity().clone();
    let changed = vec![IdentityChange {
        claim: "tenant_id/org_id",
        recorded: Some("org-a".to_string()),
        presented: Some("org-b".to_string()),
    }];

    let dry = device.client.dry_run(&device.vault, SyncDirection::Both).await;
    let pass = device.sync(SyncDirection::Both).await;
    for (what, outcome) in [("dry run", dry), ("pass", pass)] {
        log.line(format!("{what}: {outcome:?}"));
        match outcome {
            Err(SyncError::RelayIdentityChanged {
                relay,
                changes,
                violations,
                ..
            }) => {
                assert_eq!(relay, configured, "{what}");
                assert_eq!(changes, changed, "{what}");
                assert_eq!(violations, vec![rollback(2, 1)], "{what}");
            }
            other => panic!("the {what} was not refused as an identity change: {other:?}"),
        }
    }
    assert_eq!(device.floor(&object()), Some(2), "the floors are kept");
    assert_eq!(
        device.local(&object()),
        ("second".to_string(), 2, Some(2)),
        "the local copy stays"
    );

    let accepted = device.client.accept_relay_identity(&device.vault).expect("accept");
    assert_eq!(accepted, changed, "the accepted change");
    let after = device.sync(SyncDirection::Pull).await;
    log.line(format!("accepted: {after:?}"));
    assert_eq!(
        alerted(after).relay_integrity,
        vec![rollback(2, 1)],
        "the floors still apply"
    );
    assert_eq!(
        device.client.accept_relay_identity(&device.vault).expect("accept again"),
        Vec::<IdentityChange>::new(),
        "nothing left to accept"
    );
}
