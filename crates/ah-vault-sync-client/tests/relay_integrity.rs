// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Relay integrity through the **real** [`VaultSyncClient`]
//! (`specs/Credential-Threat-Model.md` control 8, threat T6): the version a
//! relay acknowledged for an object is a floor of that relay.
//!
//! - A pull the relay answers with an acknowledged object **below** its floor
//!   (listed lower, or listed higher and served lower) refuses that object
//!   with a relay integrity alert ([`SyncReport::relay_integrity`], and
//!   [`SyncError::RelayIntegrity`] for a caller that fails closed), and the
//!   local copy and its ledger entry stay as they were.
//! - A pull the relay answers **without** an acknowledged object (left out of
//!   the listing, or listed and then not found) is refused the same way,
//!   while the objects the relay still holds are pulled as usual.
//! - The push conflict path (what `ah credentials sync` uses) neither papers a
//!   dropped object over with an upload at version 1 nor lets a rolled-back
//!   copy set the next version: both are the same refusal. A put the relay
//!   stores only because it lost the acknowledged version is reported too,
//!   and a put the relay acknowledges at another version than it was asked to
//!   store is not recorded.
//! - Floors are kept per **configured** relay vault (the configured server and
//!   vault, never a claim of the token the relay's server issues): a switch to
//!   another server starts fresh floors there, the first server's floors
//!   still apply on the way back, and the acknowledged versions of a vault
//!   synced before floors were kept per relay become floors of the relay it
//!   syncs with.
//! - A renewed token naming another org or user under the same configured
//!   server keeps the floors and refuses the pass, and a relay that presents
//!   itself as reset or as another vault is still held to its floors.
//! - A push back on a relay the vault left presents the version that relay
//!   last acknowledged as its base: a newer copy another device put there
//!   meanwhile is resolved as a conflict, never overwritten.
//! - Two overlapping passes of one vault never lower a floor: an answer that
//!   arrives after the other pass recorded a newer version is dropped.
//! - A forward pull is applied as before (the control).
//! - A relay that really lost data is synced again only after the explicit
//!   user action [`VaultSyncClient::accept_relay_loss`].
//!
//! # Mocks
//!
//! - **Vault relay**: the in-process blind object store of [`common`] (its
//!   module docs give the justification), told to lie: roll an object back,
//!   drop it, serve another version than it lists, answer late, or report
//!   itself reset.

#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

mod common;

use ah_vault_sync_client::{RelayIntegrityViolation, SyncDirection, SyncReport};
use serde_json::json;

use common::*;

// ---------------------------------------------------------------------------
// Pull
// ---------------------------------------------------------------------------

/// The control: a newer version another host of the vault pushed is pulled
/// and installed, its version becomes the floor, and nothing is alerted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_forward_pull_installs_the_newer_version() {
    let log = TestLog::new("a_forward_pull_installs_the_newer_version");
    let (url, relay) = start_relay().await;
    let (mut device, _) = acknowledged_at_two(&url, &relay).await;
    let mut other_host = device.copy(&url);
    other_host.seal(&object(), "third");
    other_host
        .sync(SyncDirection::Push)
        .await
        .expect("the other host pushes version 3");
    assert_eq!(relay.get(&object()).map(|(version, _)| version), Some(3));

    let report = device.sync(SyncDirection::Pull).await;
    log.line(format!("forward pull: {report:?}"));
    let report = report.expect("a forward pull is applied");
    assert_eq!(report.pulled, vec![object()], "{report:?}");
    assert!(report.relay_integrity.is_empty(), "{report:?}");
    assert!(report.ensure_relay_integrity().is_ok());
    assert_eq!(
        device.local(&object()),
        ("third".to_string(), 3, Some(3)),
        "the newer copy is installed and acknowledged"
    );
}

/// A relay that lists an acknowledged object below the version it
/// acknowledged (a rollback) is refused; the local copy stays. A preview of
/// the pass refuses it too, and plans nothing for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pull_refuses_an_object_listed_below_its_acknowledged_version() {
    let log = TestLog::new("a_pull_refuses_an_object_listed_below_its_acknowledged_version");
    let (url, relay) = start_relay().await;
    let (mut device, first) = acknowledged_at_two(&url, &relay).await;
    relay.set(&object(), 1, &first);

    let outcome = device.sync(SyncDirection::Pull).await;
    log.line(format!("pull over a rollback: {outcome:?}"));
    assert_eq!(
        device.local(&object()),
        ("second".to_string(), 2, Some(2)),
        "the local copy and its acknowledged version stay"
    );
    let report = alerted(outcome);
    assert_eq!(report.relay_integrity, vec![rollback(2, 1)]);
    assert!(
        report.pulled.is_empty() && report.unchanged.is_empty(),
        "a refused object is neither pulled nor in sync: {report:?}"
    );

    let preview = device.client.dry_run(&device.vault, SyncDirection::Both).await;
    log.line(format!("preview over a rollback: {preview:?}"));
    let preview = alerted(preview);
    assert_eq!(preview.relay_integrity, vec![rollback(2, 1)]);
    assert!(
        preview.pushed.is_empty() && preview.pulled.is_empty() && preview.conflicts.is_empty(),
        "the preview plans nothing for a refused object: {preview:?}"
    );
}

/// A relay that lists a newer version but serves an older copy below the
/// acknowledged version is refused before the copy is installed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pull_refuses_an_older_copy_served_behind_a_newer_listing() {
    let log = TestLog::new("a_pull_refuses_an_older_copy_served_behind_a_newer_listing");
    let (url, relay) = start_relay().await;
    let (mut device, first) = acknowledged_at_two(&url, &relay).await;
    let (_, current) = relay.get(&object()).expect("stored");
    relay.set(&object(), 3, &current);
    relay.serve(&object(), Some((1, &first)));

    let outcome = device.sync(SyncDirection::Pull).await;
    log.line(format!(
        "pull of a copy served below the floor: {outcome:?}"
    ));
    assert_eq!(
        device.local(&object()),
        ("second".to_string(), 2, Some(2)),
        "the older copy must not replace the local one"
    );
    let report = alerted(outcome);
    assert_eq!(report.relay_integrity, vec![rollback(2, 1)]);
    assert!(report.pulled.is_empty(), "{report:?}");
}

/// A relay that leaves an acknowledged object out of its listing (a
/// deletion) is refused for that object; the local copy stays, and the pass
/// goes on: a newer version of an object the relay still holds is pulled.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pull_refuses_a_listing_without_an_acknowledged_object() {
    let log = TestLog::new("a_pull_refuses_a_listing_without_an_acknowledged_object");
    let (url, relay) = start_relay().await;
    let (mut device, _) = acknowledged_at_two(&url, &relay).await;
    device.seal(&other_object(), "other");
    device.sync(SyncDirection::Push).await.expect("push the other object");
    let mut other_host = device.copy(&url);
    other_host.seal(&other_object(), "other-newer");
    other_host
        .sync(SyncDirection::Push)
        .await
        .expect("the other host pushes the other object at version 2");
    relay.remove(&object());

    let outcome = device.sync(SyncDirection::Pull).await;
    log.line(format!("pull without an acknowledged object: {outcome:?}"));
    assert_eq!(
        device.local(&object()),
        ("second".to_string(), 2, Some(2)),
        "the local copy and its acknowledged version stay"
    );
    assert_eq!(
        device.local(&other_object()),
        ("other-newer".to_string(), 2, Some(2)),
        "the object the relay still holds is pulled"
    );
    let report = alerted(outcome);
    assert_eq!(report.relay_integrity, vec![missing(2)]);
    assert_eq!(report.pulled, vec![other_object()], "{report:?}");
}

/// A relay that lists an acknowledged object and then answers 404 for it is
/// refused the same way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pull_refuses_an_acknowledged_object_the_relay_no_longer_serves() {
    let log = TestLog::new("a_pull_refuses_an_acknowledged_object_the_relay_no_longer_serves");
    let (url, relay) = start_relay().await;
    let (mut device, _) = acknowledged_at_two(&url, &relay).await;
    let (_, current) = relay.get(&object()).expect("stored");
    relay.set(&object(), 3, &current);
    relay.serve(&object(), None);

    let outcome = device.sync(SyncDirection::Pull).await;
    log.line(format!("pull of an object answered 404: {outcome:?}"));
    assert_eq!(
        device.local(&object()),
        ("second".to_string(), 2, Some(2)),
        "the local copy and its acknowledged version stay"
    );
    assert_eq!(alerted(outcome).relay_integrity, vec![missing(2)]);
}

// ---------------------------------------------------------------------------
// Push conflicts (`push_objects`, as `ah credentials sync` drives it)
// ---------------------------------------------------------------------------

/// A local change whose put meets a relay that dropped the acknowledged
/// object is refused, not uploaded afresh at version 1 (which would also
/// lower the floor to 1).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_conflict_refuses_a_relay_that_dropped_the_object() {
    let log = TestLog::new("a_push_conflict_refuses_a_relay_that_dropped_the_object");
    let (url, relay) = start_relay().await;
    let (mut device, _) = acknowledged_at_two(&url, &relay).await;
    device.seal(&object(), "local-change");
    relay.remove(&object());

    let mut report = SyncReport::default();
    let outcome = device.client.push_objects(&mut device.vault, &[object()], &mut report).await;
    log.line(format!(
        "push over a dropped object: {outcome:?} {report:?}"
    ));
    assert_eq!(
        device.local(&object()),
        ("local-change".to_string(), 3, Some(2)),
        "the local change and the acknowledged version stay"
    );
    assert_eq!(
        relay.get(&object()),
        None,
        "nothing was uploaded over the alert"
    );
    let report = alerted(outcome.map(|()| report));
    assert_eq!(report.relay_integrity, vec![missing(2)]);
    assert!(report.pushed.is_empty(), "{report:?}");
}

/// A local change whose put meets a relay rolled back below the acknowledged
/// version is refused: the rolled-back copy neither wins the conflict nor
/// sets the version of the next put.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_conflict_refuses_a_copy_below_the_acknowledged_version() {
    let log = TestLog::new("a_push_conflict_refuses_a_copy_below_the_acknowledged_version");
    let (url, relay) = start_relay().await;
    let (mut device, first) = acknowledged_at_two(&url, &relay).await;
    device.seal(&object(), "local-change");
    relay.set(&object(), 1, &first);

    let mut report = SyncReport::default();
    let outcome = device.client.push_objects(&mut device.vault, &[object()], &mut report).await;
    log.line(format!("push over a rollback: {outcome:?} {report:?}"));
    assert_eq!(
        device.local(&object()),
        ("local-change".to_string(), 3, Some(2)),
        "the local change and the acknowledged version stay"
    );
    assert_eq!(
        relay.get(&object()),
        Some((1, first)),
        "nothing was uploaded over the alert"
    );
    let report = alerted(outcome.map(|()| report));
    assert_eq!(report.relay_integrity, vec![rollback(2, 1)]);
    assert!(report.pushed.is_empty(), "{report:?}");
}

/// An unchanged object put again (`ah credentials sync` puts every object of
/// the ledger) to a relay that dropped it is stored: the relay no longer holds
/// the version that would refuse the put as stale. The put restores the copy,
/// and the loss is still an alert instead of passing unnoticed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_put_the_relay_stores_over_a_dropped_object_still_alerts() {
    let log = TestLog::new("a_put_the_relay_stores_over_a_dropped_object_still_alerts");
    let (url, relay) = start_relay().await;
    let mut device = Device::new(&url);
    device.seal(&object(), "only");
    device.sync(SyncDirection::Push).await.expect("push version 1");
    assert_eq!(device.local(&object()), ("only".to_string(), 1, Some(1)));
    relay.remove(&object());

    let mut report = SyncReport::default();
    let outcome = device.client.push_objects(&mut device.vault, &[object()], &mut report).await;
    log.line(format!("put over a dropped object: {outcome:?} {report:?}"));
    assert_eq!(
        device.local(&object()),
        ("only".to_string(), 1, Some(1)),
        "the acknowledged version stays"
    );
    assert_eq!(
        relay.get(&object()).map(|(version, _)| version),
        Some(1),
        "the put restored the copy"
    );
    let report = alerted(outcome.map(|()| report));
    assert_eq!(report.relay_integrity, vec![missing(1)]);
    assert_eq!(report.pushed, vec![object()], "{report:?}");
}

/// The same for a relay rolled back by exactly one version: the put of the
/// unchanged copy is stored over the older one, and the rollback is still an
/// alert.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_put_the_relay_stores_over_a_rolled_back_object_still_alerts() {
    let log = TestLog::new("a_put_the_relay_stores_over_a_rolled_back_object_still_alerts");
    let (url, relay) = start_relay().await;
    let (mut device, first) = acknowledged_at_two(&url, &relay).await;
    relay.set(&object(), 1, &first);

    let mut report = SyncReport::default();
    let outcome = device.client.push_objects(&mut device.vault, &[object()], &mut report).await;
    log.line(format!(
        "put over a rolled-back object: {outcome:?} {report:?}"
    ));
    assert_eq!(
        device.local(&object()),
        ("second".to_string(), 2, Some(2)),
        "the acknowledged version stays"
    );
    assert_eq!(
        relay.get(&object()).map(|(version, _)| version),
        Some(2),
        "the put restored the copy"
    );
    let report = alerted(outcome.map(|()| report));
    assert_eq!(report.relay_integrity, vec![rollback(2, 1)]);
}

/// A put the relay acknowledges at another version than the one it was asked
/// to store (a relay lying about its own write) is not recorded: a higher
/// version would become a floor the relay never stored, and a lower one would
/// hide a rollback. The contradiction is an alert, the local change stays
/// unsynced, and once the relay acknowledges honestly the next pass records
/// the version it stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_put_acknowledged_at_another_version_is_not_recorded() {
    let log = TestLog::new("a_put_acknowledged_at_another_version_is_not_recorded");
    for answered in [7, 1] {
        let (url, relay) = start_relay().await;
        let (mut device, _) = acknowledged_at_two(&url, &relay).await;
        device.seal(&object(), "local-change");
        relay.acknowledge_puts_as(Some(answered));

        let mut report = SyncReport::default();
        let outcome = device.client.push_objects(&mut device.vault, &[object()], &mut report).await;
        log.line(format!(
            "put acknowledged as {answered}: {outcome:?} {report:?}"
        ));
        assert_eq!(
            device.local(&object()),
            ("local-change".to_string(), 3, Some(2)),
            "the version the relay claims ({answered}) is not recorded"
        );
        assert_eq!(
            device.floor(&object()),
            Some(2),
            "nor does it move the floor ({answered})"
        );
        let report = alerted(outcome.map(|()| report));
        assert_eq!(report.relay_integrity, vec![misacknowledged(3, answered)]);
        assert!(report.pushed.is_empty(), "{report:?}");

        relay.acknowledge_puts_as(None);
        let honest = device.sync(SyncDirection::Both).await;
        log.line(format!("pass with honest acknowledgements: {honest:?}"));
        let honest = honest.expect("a pass with honest acknowledgements");
        assert!(honest.relay_integrity.is_empty(), "{honest:?}");
        assert_eq!(
            device.local(&object()),
            ("local-change".to_string(), 3, Some(3)),
            "the version the relay stored is recorded ({answered})"
        );
        assert_eq!(device.floor(&object()), Some(3));
    }
}

// ---------------------------------------------------------------------------
// Floors per relay
// ---------------------------------------------------------------------------

/// Floors belong to the relay vault that acknowledged them. A switch to
/// another server starts fresh floors there: the new server holds none of the
/// objects the first one acknowledged, which is no relay loss, and the vault
/// syncs with it as usual. Back on the first server, its floors still apply:
/// a rollback there is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_switch_starts_fresh_floors_and_the_first_servers_still_apply() {
    let log = TestLog::new("a_server_switch_starts_fresh_floors_and_the_first_servers_still_apply");
    let (url_a, relay_a) = start_relay().await;
    let (url_b, relay_b) = start_relay().await;
    let (mut device, first) = acknowledged_at_two(&url_a, &relay_a).await;

    device.client = client(&url_b);
    let switched = device.sync(SyncDirection::Both).await;
    log.line(format!("pass against the new server: {switched:?}"));
    let switched = switched.expect("a pass against a new server");
    assert!(
        switched.relay_integrity.is_empty(),
        "a new server is not a relay that lost the vault's objects: {switched:?}"
    );
    assert!(
        relay_b.get(&object()).is_some(),
        "the vault's object is pushed to the new server"
    );

    device.client = client(&url_a);
    let back = device.sync(SyncDirection::Both).await;
    log.line(format!("pass back on the first server: {back:?}"));
    let back = back.expect("a pass back on the first server");
    assert!(back.relay_integrity.is_empty(), "{back:?}");
    assert_eq!(device.floor(&object()), Some(2));

    relay_a.set(&object(), 1, &first);
    let outcome = device.sync(SyncDirection::Pull).await;
    log.line(format!(
        "pull over a rollback on the first server: {outcome:?}"
    ));
    assert_eq!(
        alerted(outcome).relay_integrity,
        vec![rollback(2, 1)],
        "the first server's floors still apply"
    );
}

/// A vault synced before floors were kept per relay holds its acknowledged
/// versions only in the ledger. Its next pass makes them floors of the relay
/// it syncs with, so a rollback there is still refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acknowledged_versions_in_the_ledger_become_floors_of_the_current_relay() {
    let log =
        TestLog::new("acknowledged_versions_in_the_ledger_become_floors_of_the_current_relay");
    let (url, relay) = start_relay().await;
    let (mut device, first) = acknowledged_at_two(&url, &relay).await;
    let store = device.vault.paths().vault_dir().join(ah_vault_sync_client::floors::FLOORS_FILE);
    assert!(
        store.is_file(),
        "the passes so far kept their floors in the store"
    );
    std::fs::remove_file(&store).expect("remove the store, as before floors were kept per relay");

    relay.set(&object(), 1, &first);
    let outcome = device.sync(SyncDirection::Pull).await;
    log.line(format!(
        "pull over a rollback, floors from the ledger: {outcome:?}"
    ));
    assert_eq!(
        device.local(&object()),
        ("second".to_string(), 2, Some(2)),
        "the local copy stays"
    );
    assert_eq!(
        alerted(outcome).relay_integrity,
        vec![rollback(2, 1)],
        "the ledger's acknowledged version is a floor of the current relay"
    );
    assert!(store.is_file(), "the store is created from the ledger");
}

// ---------------------------------------------------------------------------
// Overlapping passes of one vault
// ---------------------------------------------------------------------------

/// Two passes of one vault overlap (the daemon and `ah credentials sync`). The
/// relay answers one pass's fetch late, after the other pass installed and
/// recorded a newer version of the object: the late, older copy must neither
/// replace the local copy nor lower the floor. Neither is it an alert: the
/// relay served it before it acknowledged the newer version.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_late_answer_to_an_overlapping_pass_never_lowers_the_floor() {
    let log = TestLog::new("a_late_answer_to_an_overlapping_pass_never_lowers_the_floor");
    let (url, relay) = start_relay().await;
    let mut device = Device::new(&url);
    device.seal(&object(), "first");
    device.sync(SyncDirection::Push).await.expect("push version 1");
    let mut other_host = device.copy(&url);
    other_host.seal(&object(), "second");
    other_host
        .sync(SyncDirection::Push)
        .await
        .expect("the other host pushes version 2");

    // The first pass fetches version 2, and the relay answers it only once
    // the overlapping pass has installed version 3.
    let (arrived, release) = relay.hold_next_get(&object());
    let (mut second_vault, second_client) = device.second_handle(&url);
    let late_pass = device.client.sync_once(&mut device.vault, SyncDirection::Pull);
    let overlapping_pass = async {
        arrived.notified().await;
        other_host.seal(&object(), "third");
        other_host
            .sync(SyncDirection::Push)
            .await
            .expect("the other host pushes version 3");
        let report = second_client.sync_once(&mut second_vault, SyncDirection::Pull).await;
        release.notify_one();
        report
    };
    let (late, overlapping) = tokio::join!(late_pass, overlapping_pass);
    log.line(format!("overlapping pass: {overlapping:?}"));
    log.line(format!("late pass: {late:?}"));
    let overlapping = overlapping.expect("the overlapping pass");
    assert_eq!(overlapping.pulled, vec![object()], "{overlapping:?}");
    let late = late.expect("the late pass");
    assert!(late.relay_integrity.is_empty(), "{late:?}");
    assert!(
        late.pulled.is_empty(),
        "the late copy is not installed: {late:?}"
    );

    assert_eq!(
        device.local(&object()),
        ("third".to_string(), 3, Some(3)),
        "the newer copy and its acknowledged version stay"
    );
    assert_eq!(
        device.floor(&object()),
        Some(3),
        "the floor stays at the newer acknowledgement"
    );
}

// ---------------------------------------------------------------------------
// The explicit user action
// ---------------------------------------------------------------------------

/// A relay that really lost an object (reset or replaced) stays an alert,
/// with nothing uploaded, until the user accepts the loss; then the next pass
/// uploads the local copy again, its new version is the floor, and the pass
/// after that is quiet.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_accepted_relay_loss_is_uploaded_again() {
    let log = TestLog::new("an_accepted_relay_loss_is_uploaded_again");
    let (url, relay) = start_relay().await;
    let (mut device, _) = acknowledged_at_two(&url, &relay).await;
    relay.remove(&object());
    let puts = relay.puts();

    let refused = device.sync(SyncDirection::Both).await;
    log.line(format!("pass over the lost object: {refused:?}"));
    assert_eq!(alerted(refused).relay_integrity, vec![missing(2)]);
    assert_eq!(relay.puts(), puts, "no put over the alert");
    let again = device.sync(SyncDirection::Both).await;
    assert_eq!(
        alerted(again).relay_integrity,
        vec![missing(2)],
        "the alert stays until accepted"
    );
    assert_eq!(relay.puts(), puts, "still no put over the alert");

    let accepted = device
        .client
        .accept_relay_loss(&device.vault, &[object(), other_object()])
        .expect("accept");
    assert_eq!(
        accepted,
        vec![object()],
        "only an acknowledged object has a floor to drop"
    );
    let report = device.sync(SyncDirection::Both).await;
    log.line(format!("pass after the accepted loss: {report:?}"));
    let report = report.expect("the accepted loss is synced");
    assert!(report.pushed.contains(&object()), "{report:?}");
    assert!(report.relay_integrity.is_empty(), "{report:?}");
    // The relay's counter is walked back up to the version the ledger
    // acknowledged (stored at 1, then 2), never restarted below it: a push
    // recorded at 1 would lower the ledger and leave the older copies the
    // relay may still hold at 2 installable.
    assert_eq!(relay.get(&object()).map(|(version, _)| version), Some(2));
    assert_eq!(
        device.local(&object()),
        ("second".to_string(), 2, Some(2)),
        "the ledger never goes back"
    );
    assert_eq!(
        device.floor(&object()),
        Some(2),
        "the floor is the walked version"
    );
    let puts = relay.puts();
    let quiet = device.sync(SyncDirection::Both).await.expect("a quiet pass");
    assert!(quiet.relay_integrity.is_empty(), "{quiet:?}");
    assert_eq!(relay.puts(), puts, "and then left alone");
}

/// A relay restored from an older copy is reconciled once the user accepts
/// it: the fresher local copy is pushed over it at the relay's next version.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_accepted_rollback_is_reconciled() {
    let log = TestLog::new("an_accepted_rollback_is_reconciled");
    let (url, relay) = start_relay().await;
    let (mut device, first) = acknowledged_at_two(&url, &relay).await;
    relay.set(&object(), 1, &first);
    let puts = relay.puts();

    let refused = device.sync(SyncDirection::Both).await;
    log.line(format!("pass over the rollback: {refused:?}"));
    assert_eq!(alerted(refused).relay_integrity, vec![rollback(2, 1)]);
    assert_eq!(relay.puts(), puts, "no put over the alert");

    device.client.accept_relay_loss(&device.vault, &[object()]).expect("accept");
    let report = device.sync(SyncDirection::Both).await;
    log.line(format!("pass after the accepted rollback: {report:?}"));
    let report = report.expect("the accepted rollback is reconciled");
    assert!(report.relay_integrity.is_empty(), "{report:?}");
    assert_eq!(relay.get(&object()).map(|(version, _)| version), Some(2));
    assert_eq!(
        device.local(&object()),
        ("second".to_string(), 2, Some(2)),
        "the local copy won and is acknowledged again"
    );
}

// ---------------------------------------------------------------------------
// The configured relay vault
// ---------------------------------------------------------------------------

/// The floors are keyed by what the client configures (the server, and the
/// vault), never by the token's claims, which the relay's own server issues
/// and renews. A renewed token that names another org (`tenant_id`) or user
/// (`sub`) under the same configured server keeps the floors: the pass is
/// refused with an alert naming the claim, nothing is pushed or pulled, and
/// it stays refused. A renewal of the same identity syncs as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_renewed_token_naming_another_identity_keeps_the_floors_and_is_refused() {
    let log =
        TestLog::new("a_renewed_token_naming_another_identity_keeps_the_floors_and_is_refused");
    for (renewed, claim, recorded, presented) in [
        (ORG_B_USER_1, "tenant_id", "org-a", "org-b"),
        (ORG_A_USER_2, "sub", "user-1", "user-2"),
    ] {
        let (url, relay) = start_relay().await;
        let (mut device, _) = acknowledged_at_two_as(&url, &relay, ORG_A_USER_1).await;
        device.client = client_with_token(&url, ORG_A_USER_1_RENEWED);
        let same = device.sync(SyncDirection::Both).await;
        log.line(format!("renewed, same identity: {same:?}"));
        let same = same.expect("a renewal of the same identity syncs");
        assert!(same.relay_integrity.is_empty(), "{same:?}");
        let puts = relay.puts();

        device.client = client_with_token(&url, renewed);
        let outcome = device.sync(SyncDirection::Both).await;
        log.line(format!("renewed for another {claim}: {outcome:?}"));
        let message = refused(outcome);
        assert!(
            message.contains(claim) && message.contains(recorded) && message.contains(presented),
            "the alert names the claim and both of its values: {message}"
        );
        assert_eq!(
            device.floor(&object()),
            Some(2),
            "the floors are kept ({claim})"
        );
        assert_eq!(relay.puts(), puts, "nothing is pushed ({claim})");
        assert_eq!(
            device.local(&object()),
            ("second".to_string(), 2, Some(2)),
            "the local copy stays ({claim})"
        );
        let again = device.sync(SyncDirection::Pull).await;
        log.line(format!("again: {again:?}"));
        refused(again);
    }
}

/// A relay that presents itself as reset, or as another vault, under the
/// same configured server and vault is still held to the floors it
/// acknowledged: an object it lists below its floor, or no longer lists, is
/// an alert. Said in its listing alone, that is a pass with an alert per
/// object; said with a renewed token naming another identity, the pass is
/// refused, and the refusal still names each of those objects.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relay_presenting_itself_as_reset_still_alerts_on_lower_and_missing_objects() {
    let log = TestLog::new(
        "a_relay_presenting_itself_as_reset_still_alerts_on_lower_and_missing_objects",
    );
    let (url, relay) = start_relay().await;
    let (mut device, first) = acknowledged_at_two_as(&url, &relay, ORG_A_USER_1).await;
    device.seal(&other_object(), "other");
    device.sync(SyncDirection::Push).await.expect("push the other object");
    let other_missing = RelayIntegrityViolation::Missing {
        object_id: other_object(),
        acknowledged: 1,
    };
    relay.set(&object(), 1, &first);
    relay.remove(&other_object());
    relay.report_in_listing(json!({"reset": true, "vaultId": "a-new-vault", "epoch": 2}));

    let reported = device.sync(SyncDirection::Pull).await;
    log.line(format!("the listing reports a reset: {reported:?}"));
    let alerts = alerted(reported).relay_integrity;
    assert_eq!(alerts.len(), 2, "{alerts:?}");
    assert!(
        alerts.contains(&rollback(2, 1)) && alerts.contains(&other_missing),
        "{alerts:?}"
    );

    device.client = client_with_token(&url, ORG_B_USER_1);
    let renewed = device.sync(SyncDirection::Both).await;
    log.line(format!(
        "the token is renewed as another identity: {renewed:?}"
    ));
    let message = refused(renewed);
    for alert in [rollback(2, 1), other_missing] {
        assert!(
            message.contains(&alert.to_string()),
            "the refusal names {alert}: {message}"
        );
    }
    assert_eq!(device.floor(&object()), Some(2), "the floors are kept");
    assert_eq!(
        device.local(&object()),
        ("second".to_string(), 2, Some(2)),
        "the local copy stays"
    );
}

/// After the vault synced with another relay, its ledger versions follow
/// that relay's counter. Back on the first relay, which another device of the
/// vault advanced meanwhile, the local copy must not be put over the newer
/// copy because its ledger version happens to be the next one there: the put
/// presents the version this relay last acknowledged as its base, the relay
/// refuses it as stale, and the conflict is resolved (here the other device's
/// copy is the fresher one, and stays).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_after_switching_back_never_overwrites_a_newer_copy() {
    let log = TestLog::new("a_push_after_switching_back_never_overwrites_a_newer_copy");
    let (url_a, relay_a) = start_relay().await;
    let (url_b, _relay_b) = start_relay().await;
    let (mut device, _) = acknowledged_at_two(&url_a, &relay_a).await;
    let mut other_device = device.copy(&url_a);

    // A while on relay B: three changes, the ledger following B's counter.
    device.client = client(&url_b);
    device.sync(SyncDirection::Both).await.expect("the first pass on relay B");
    for month in ["01", "02", "03"] {
        device.seal_refreshed(
            &object(),
            &format!("on-b-{month}"),
            &format!("2026-{month}-01T00:00:00Z"),
        );
        device.sync(SyncDirection::Both).await.expect("a pass on relay B");
    }
    // Relay B's counter was first walked up to the version the ledger
    // acknowledged on relay A (2), then each change was stored above it.
    assert_eq!(device.local(&object()), ("on-b-03".to_string(), 5, Some(5)));

    // Meanwhile the other device puts a fresher copy on relay A, version 3:
    // the version after the device's ledger version 4 is not free there.
    other_device.seal_refreshed(&object(), "newer-on-a", "2026-06-01T00:00:00Z");
    other_device
        .sync(SyncDirection::Push)
        .await
        .expect("the other device pushes version 3");
    let newer = relay_a.get(&object()).expect("stored");
    assert_eq!(newer.0, 3);

    device.client = client(&url_a);
    let back = device.sync(SyncDirection::Both).await;
    log.line(format!("pass back on relay A: {back:?}"));
    let back = back.expect("a pass back on relay A");
    assert!(
        back.conflicts.contains(&object()),
        "the stale put goes through conflict resolution: {back:?}"
    );
    // The fresher copy wins on its content. Its version (3) is below the one
    // the ledger acknowledged (5, on relay B), so it never becomes the
    // device's: the content is taken as a local write and stored above it.
    assert_eq!(
        device.local(&object()),
        ("newer-on-a".to_string(), 6, Some(6)),
        "the fresher copy won the conflict, above the acknowledged version"
    );
    let (version, _) = relay_a.get(&object()).expect("stored");
    assert_eq!(version, 6);
    assert_ne!(relay_a.get(&object()), Some(newer));
    other_device.sync(SyncDirection::Pull).await.expect("the other device pulls");
    assert_eq!(
        other_device.local(&object()).0,
        "newer-on-a",
        "the newer content on relay A is not overwritten by the stale one"
    );
}
