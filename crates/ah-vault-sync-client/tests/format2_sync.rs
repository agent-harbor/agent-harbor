// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Format 2 through the **real** [`VaultSyncClient`]
//! (`specs/Platform-Login-and-Credential-Sync.md` § "Object binding",
//! `specs/Credential-Threat-Model.md` control 8): with the floors, a relay can
//! no longer present an older copy of a personal object as a current one.
//!
//! - Format-2 copies round-trip between two devices of a vault, each bound at
//!   the version the relay stores it at.
//! - A rollback is refused once the floor is set: an older ciphertext
//!   relabelled with a version above the floor does not open under that
//!   version, and a fetch that serves an older version than it listed is
//!   refused; nothing is installed and the floor stays.
//! - A copy that does not open under the vault's keys (another vault's) is
//!   refused in format 1 too, and never replaces the device's own copy.
//! - A push binds the relay's version: after two local writes between passes
//!   the copy is re-bound to the floor + 1 the relay stores it at.
//! - A new device's first pass takes the vault's format from the relay's
//!   copies that open: a format-2 copy writes the marker before anything is
//!   installed, and the format-1 copies are then refused as downgrades;
//!   without one, the device starts in format 1.
//! - A device holding objects that is served a format-2 copy of a vault it
//!   has not migrated pauses the vault's sync until its user runs the step.
//! - A format-1 copy served to a migrated vault is a format downgrade.
//! - A locked vault installs nothing, and pulls the copy once unlocked.
//! - The relay readers ([`VaultSyncClient::read_object`],
//!   [`VaultSyncClient::read_listed_objects`]) open a copy only under the
//!   relay's labels, refuse a copy below the floor or missing, and install
//!   nothing.
//!
//! # Mocks
//!
//! - **Vault relay**: the in-process blind object store of [`common`] (its
//!   module docs give the justification), told to relabel, roll back and
//!   serve another version than it lists.

#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

mod common;

use ah_vault::{ObjectFormat, SealedObject};
use ah_vault_crypto::vault_format::MarkerVerdict;
use ah_vault_sync_client::objectkind::{self, WireObject};
use ah_vault_sync_client::{RelayIntegrityViolation, SyncDirection, SyncReport};

use common::*;

/// A third object, written by a device that never migrated the vault.
fn lagging_object() -> String {
    ah_vault::object_id("lagging", "gemini")
}

/// The personal object a relay copy (hex) carries.
fn relay_copy(hex: &str) -> SealedObject {
    match objectkind::decode(hex).expect("a wire object") {
        WireObject::Personal(object) => object,
        other => panic!("not a personal object: {other:?}"),
    }
}

/// A device whose vault was migrated to format 2 after it sealed `object()`
/// as `token`.
fn migrated_device(url: &str, token: &str) -> Device {
    let mut device = Device::new(url);
    device.seal(&object(), token);
    device.vault.migrate_to_format_2().expect("the migration step");
    device
}

/// A new device of `device`'s vault: its keys, and nothing of its objects,
/// ledger, floors or format markers (as a device enrolled into the vault
/// holds before its first pass).
fn new_device_of(device: &Device, url: &str) -> Device {
    let fresh = device.copy(url);
    let paths = fresh.vault.paths().clone();
    let vault_dir = paths.vault_dir();
    std::fs::remove_dir_all(paths.objects_dir()).expect("drop the objects");
    for path in [
        paths.sync_state_file(),
        vault_dir.join(ah_vault_sync_client::floors::FLOORS_FILE),
        paths.format_markers_file(),
    ] {
        if path.exists() {
            std::fs::remove_file(&path).expect("drop a state file");
        }
    }
    assert!(fresh.vault.holds_no_object().expect("holds"));
    fresh
}

fn unauthenticated(presented: i64) -> RelayIntegrityViolation {
    RelayIntegrityViolation::Unauthenticated {
        object_id: object(),
        presented,
    }
}

fn ok(outcome: Result<SyncReport, ah_vault_sync_client::SyncError>) -> SyncReport {
    outcome.unwrap_or_else(|error| panic!("the pass failed: {error}"))
}

/// The control: format-2 copies round-trip between two devices of a vault.
/// Each push binds the copy at the version the relay stores it at, and a
/// pull installs a copy that opened under the version the listing named.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn format_2_copies_round_trip_between_two_devices() {
    let log = TestLog::new("format_2_copies_round_trip_between_two_devices");
    let (url, relay) = start_relay().await;
    let mut first = migrated_device(&url, "first");
    let report = ok(first.sync(SyncDirection::Push).await);
    log.line(format!("first push: {report:?}"));
    assert_eq!(first.local(&object()), ("first".to_string(), 1, Some(1)));
    let (version, hex) = relay.get(&object()).expect("stored");
    let stored = relay_copy(&hex);
    assert_eq!(version, 1);
    assert_eq!(stored.format(), ObjectFormat::Format2);
    assert_eq!(
        stored.bound_version,
        Some(1),
        "bound at the relay's version"
    );

    let mut second = first.copy(&url);
    second.seal(&object(), "second");
    let report = ok(second.sync(SyncDirection::Push).await);
    log.line(format!("second push: {report:?}"));
    assert_eq!(
        relay_copy(&relay.get(&object()).expect("stored").1).bound_version,
        Some(2)
    );

    let report = ok(first.sync(SyncDirection::Pull).await);
    log.line(format!("pull: {report:?}"));
    assert_eq!(report.pulled, vec![object()]);
    assert!(report.relay_integrity.is_empty(), "{report:?}");
    assert_eq!(first.local(&object()), ("second".to_string(), 2, Some(2)));
    assert_eq!(first.floor(&object()), Some(2));
}

/// **A rollback is refused once the floor is set.** The relay presents the
/// ciphertext it held at version 1 as version 3, above the floor 2: under
/// format 1 no floor can see it, and the older copy was installed. Now it
/// does not open under version 3 and is refused as an unauthenticated copy;
/// presented under its own version 1 it is below the floor, a rollback. The
/// local copy, its ledger entry and its floor stay.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rollback_is_refused_once_the_floor_is_set() {
    let log = TestLog::new("a_rollback_is_refused_once_the_floor_is_set");
    let (url, relay) = start_relay().await;
    let mut device = migrated_device(&url, "first");
    ok(device.sync(SyncDirection::Push).await);
    let (_, first) = relay.get(&object()).expect("stored at version 1");
    device.seal(&object(), "second");
    ok(device.sync(SyncDirection::Push).await);
    assert_eq!(device.local(&object()), ("second".to_string(), 2, Some(2)));
    assert_eq!(device.floor(&object()), Some(2));

    relay.set(&object(), 3, &first);
    let outcome = device.sync(SyncDirection::Pull).await;
    log.line(format!("relabelled older copy: {outcome:?}"));
    let report = alerted(outcome);
    assert_eq!(report.relay_integrity, vec![unauthenticated(3)]);
    assert!(report.pulled.is_empty(), "{report:?}");
    assert_eq!(device.local(&object()), ("second".to_string(), 2, Some(2)));
    assert_eq!(device.floor(&object()), Some(2), "the floor stays");

    relay.set(&object(), 1, &first);
    let outcome = device.sync(SyncDirection::Pull).await;
    log.line(format!("older copy at its own version: {outcome:?}"));
    let report = alerted(outcome);
    assert_eq!(report.relay_integrity, vec![rollback(2, 1)]);
    assert_eq!(device.local(&object()), ("second".to_string(), 2, Some(2)));
}

/// A fetch must serve the version the listing named: a relay that lists
/// version 3 and serves its older version 2 (above this device's floor) is
/// refused, and nothing is installed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fetch_serving_an_older_version_than_listed_is_refused() {
    let log = TestLog::new("a_fetch_serving_an_older_version_than_listed_is_refused");
    let (url, relay) = start_relay().await;
    let mut device = migrated_device(&url, "first");
    ok(device.sync(SyncDirection::Push).await);
    let mut other_host = device.copy(&url);
    other_host.seal(&object(), "second");
    ok(other_host.sync(SyncDirection::Push).await);
    let (_, second) = relay.get(&object()).expect("stored at version 2");
    other_host.seal(&object(), "third");
    ok(other_host.sync(SyncDirection::Push).await);
    assert_eq!(relay.get(&object()).map(|(version, _)| version), Some(3));

    relay.serve(&object(), Some((2, &second)));
    let outcome = device.sync(SyncDirection::Pull).await;
    log.line(format!("served below the listing: {outcome:?}"));
    let report = alerted(outcome);
    assert_eq!(
        report.relay_integrity,
        vec![RelayIntegrityViolation::ServedBelowListing {
            object_id: object(),
            listed: 3,
            served: 2,
        }]
    );
    assert!(report.pulled.is_empty(), "{report:?}");
    assert_eq!(device.local(&object()), ("first".to_string(), 1, Some(1)));
    assert_eq!(device.floor(&object()), Some(1));
}

/// A copy that does not open under this vault's keys never replaces the
/// device's own, in format 1 too. An unlocked device that has not migrated is
/// served, above its floor, another vault's copy of the same object. The pull
/// refuses it as an unauthenticated copy, and the local copy, its ledger entry
/// and its floor stay; a pass in both directions after it completes, with the
/// same alert. Before the wiring the pull installed it over the local copy
/// (issues/2026-12-10-vault-pull-installs-a-personal-object-that-does-not-open-over-the-devices-own-copy-security.org).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_that_does_not_open_never_replaces_the_devices_own() {
    let log = TestLog::new("a_copy_that_does_not_open_never_replaces_the_devices_own");
    let (url, relay) = start_relay().await;
    let mut device = Device::new(&url);
    device.seal(&object(), "mine");
    ok(device.sync(SyncDirection::Push).await);
    assert_eq!(device.local(&object()), ("mine".to_string(), 1, Some(1)));
    assert_eq!(
        relay_copy(&relay.get(&object()).expect("stored").1).format(),
        ObjectFormat::Format1,
        "a vault that never migrated writes format 1"
    );

    let (stranger_url, stranger_relay) = start_relay().await;
    let mut stranger = Device::new(&stranger_url);
    stranger.seal(&object(), "theirs");
    ok(stranger.sync(SyncDirection::Push).await);
    let (_, foreign) = stranger_relay.get(&object()).expect("stored");
    relay.set(&object(), 2, &foreign);

    let outcome = device.sync(SyncDirection::Pull).await;
    log.line(format!("another vault's copy: {outcome:?}"));
    let report = alerted(outcome);
    assert_eq!(report.relay_integrity, vec![unauthenticated(2)]);
    assert!(report.pulled.is_empty(), "{report:?}");
    assert_eq!(device.local(&object()), ("mine".to_string(), 1, Some(1)));
    assert_eq!(device.floor(&object()), Some(1), "the floor stays");

    let outcome = device.sync(SyncDirection::Both).await;
    log.line(format!("a pass in both directions after it: {outcome:?}"));
    let report = alerted(outcome);
    assert_eq!(report.relay_integrity, vec![unauthenticated(2)]);
    assert!(report.pulled.is_empty(), "{report:?}");
    assert_eq!(device.local(&object()), ("mine".to_string(), 1, Some(1)));
    assert_eq!(device.floor(&object()), Some(1));
}

/// **A push binds the relay's version.** Two local writes between passes
/// leave the copy provisionally bound at ledger + 1 = 3; the relay stores
/// the floor + 1 = 2, so the push re-binds the copy to 2 (the payload
/// unchanged) and records the re-bound file. Another device opens it at 2.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_binds_the_version_the_relay_stores() {
    let log = TestLog::new("a_push_binds_the_version_the_relay_stores");
    let (url, relay) = start_relay().await;
    let mut device = migrated_device(&url, "first");
    ok(device.sync(SyncDirection::Push).await);
    let mut other_host = device.copy(&url);
    device.seal(&object(), "second");
    device.seal(&object(), "third");
    let provisional = device.vault.read_sealed_object(&object()).expect("read").expect("held");
    assert_eq!(provisional.bound_version, Some(3), "ledger 1 + two writes");

    let report = ok(device.sync(SyncDirection::Push).await);
    log.line(format!("push after two writes: {report:?}"));
    assert_eq!(report.pushed, vec![object()]);
    let (version, hex) = relay.get(&object()).expect("stored");
    assert_eq!(version, 2);
    let stored = relay_copy(&hex);
    assert_eq!(stored.bound_version, Some(2));
    assert_eq!(
        stored.sealed_secret, provisional.sealed_secret,
        "the payload stays"
    );
    assert_eq!(device.local(&object()), ("third".to_string(), 2, Some(2)));
    let at_rest = device.vault.read_sealed_object(&object()).expect("read").expect("held");
    assert_eq!(
        at_rest.bound_version,
        Some(2),
        "the re-bound file is recorded"
    );

    let report = ok(other_host.sync(SyncDirection::Pull).await);
    log.line(format!("pull on the other host: {report:?}"));
    assert!(report.relay_integrity.is_empty(), "{report:?}");
    assert_eq!(
        other_host.local(&object()),
        ("third".to_string(), 2, Some(2))
    );
}

/// **A new device's first pass** takes the vault's format from the relay's
/// copies that open: a format-2 copy opened, so the device writes the
/// completed marker before it installs anything, installs the format-2
/// copies, and refuses the format-1 copy a device that never migrated wrote
/// (a downgrade: not installed, no floor).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_device_takes_format_2_from_its_first_pass() {
    let log = TestLog::new("a_new_device_takes_format_2_from_its_first_pass");
    let (url, relay) = start_relay().await;
    let mut device = Device::new(&url);
    device.seal(&other_object(), "other");
    ok(device.sync(SyncDirection::Push).await);
    let mut lagging = device.copy(&url);
    device.seal(&object(), "first");
    device.vault.migrate_to_format_2().expect("the migration step");
    ok(device.sync(SyncDirection::Push).await);
    lagging.seal(&lagging_object(), "lagging");
    ok(lagging.sync(SyncDirection::Push).await);
    let (_, lagging_hex) = relay.get(&lagging_object()).expect("stored");
    assert_eq!(relay_copy(&lagging_hex).format(), ObjectFormat::Format1);

    let mut fresh = new_device_of(&device, &url);
    let report = ok(fresh.sync(SyncDirection::Pull).await);
    log.line(format!("first pass: {report:?}"));
    assert!(report.took_relay_format_2, "{report:?}");
    assert_eq!(report.format_downgrades, vec![lagging_object()]);
    assert!(report.relay_integrity.is_empty(), "{report:?}");
    assert_eq!(
        report.pulled,
        vec![other_object(), object()],
        "in listing order"
    );
    assert_eq!(
        fresh.vault.object_format_verdict().expect("verdict"),
        MarkerVerdict::Migrated
    );
    assert_eq!(fresh.local(&object()), ("first".to_string(), 1, Some(1)));
    assert_eq!(
        fresh.local(&other_object()),
        ("other".to_string(), 2, Some(2))
    );
    assert!(
        fresh.vault.read_sealed_object(&lagging_object()).expect("read").is_none(),
        "the format-1 copy is not installed"
    );
    assert_eq!(fresh.floor(&lagging_object()), None);
}

/// A new device whose relay holds no format-2 copy (the vault was never
/// migrated) starts in format 1, as a device of a vault not migrated.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_device_without_format_2_copies_starts_in_format_1() {
    let log = TestLog::new("a_new_device_without_format_2_copies_starts_in_format_1");
    let (url, _relay) = start_relay().await;
    let mut device = Device::new(&url);
    device.seal(&object(), "first");
    ok(device.sync(SyncDirection::Push).await);

    let mut fresh = new_device_of(&device, &url);
    let report = ok(fresh.sync(SyncDirection::Pull).await);
    log.line(format!("first pass: {report:?}"));
    assert!(!report.took_relay_format_2, "{report:?}");
    assert_eq!(report.pulled, vec![object()]);
    assert_eq!(
        fresh.vault.object_format_verdict().expect("verdict"),
        MarkerVerdict::NotMigrated
    );
    assert_eq!(fresh.local(&object()), ("first".to_string(), 1, Some(1)));
    let installed = fresh.vault.read_sealed_object(&object()).expect("read").expect("held");
    assert_eq!(installed.format(), ObjectFormat::Format1);
}

/// A device that holds objects of a vault it has not migrated, served a
/// format-2 copy that opens, installs nothing and pauses the vault's sync:
/// the next pass asks the relay nothing. Once its user runs the step, the
/// vault syncs again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_device_holding_objects_pauses_at_a_format_2_copy() {
    let log = TestLog::new("a_device_holding_objects_pauses_at_a_format_2_copy");
    let (url, relay) = start_relay().await;
    let mut device = Device::new(&url);
    device.seal(&object(), "first");
    ok(device.sync(SyncDirection::Push).await);
    let mut lagging = device.copy(&url);
    device.seal(&object(), "second");
    device.vault.migrate_to_format_2().expect("the migration step");
    ok(device.sync(SyncDirection::Push).await);

    let report = ok(lagging.sync(SyncDirection::Pull).await);
    log.line(format!("pull of a format-2 copy: {report:?}"));
    assert_eq!(report.migration_required, Some(object()));
    assert!(report.pulled.is_empty(), "{report:?}");
    assert_eq!(lagging.local(&object()), ("first".to_string(), 1, Some(1)));

    let puts = relay.puts();
    lagging.seal(&other_object(), "other");
    let report = ok(lagging.sync(SyncDirection::Both).await);
    log.line(format!("a paused pass: {report:?}"));
    assert_eq!(report.migration_required, Some(object()));
    assert!(
        report.pushed.is_empty() && report.pulled.is_empty(),
        "{report:?}"
    );
    assert_eq!(relay.puts(), puts, "a paused pass uploads nothing");

    lagging.vault.migrate_to_format_2().expect("the migration step");
    let report = ok(lagging.sync(SyncDirection::Push).await);
    log.line(format!("after the step: {report:?}"));
    assert_eq!(report.migration_required, None);
    assert!(report.pushed.contains(&other_object()), "{report:?}");
}

/// A format-1 copy served to a vault this device migrated binds nothing and
/// is refused as a format downgrade, even labelled above the floor: nothing
/// is installed and the floor stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_format_1_copy_on_a_migrated_vault_is_a_downgrade() {
    let log = TestLog::new("a_format_1_copy_on_a_migrated_vault_is_a_downgrade");
    let (url, relay) = start_relay().await;
    let mut device = Device::new(&url);
    device.seal(&object(), "first");
    ok(device.sync(SyncDirection::Push).await);
    let (_, format_1) = relay.get(&object()).expect("stored at version 1");
    device.vault.migrate_to_format_2().expect("the migration step");
    ok(device.sync(SyncDirection::Push).await);
    assert_eq!(device.local(&object()), ("first".to_string(), 2, Some(2)));

    relay.set(&object(), 3, &format_1);
    let report = ok(device.sync(SyncDirection::Pull).await);
    log.line(format!("format-1 copy: {report:?}"));
    assert_eq!(report.format_downgrades, vec![object()]);
    assert!(report.pulled.is_empty(), "{report:?}");
    assert_eq!(device.local(&object()), ("first".to_string(), 2, Some(2)));
    assert_eq!(device.floor(&object()), Some(2));
}

/// **A format-1 copy is refused or migrated on every read path.** A device
/// that never migrated writes the object in format 1; a device of the vault
/// migrates it with the step (the copy at rest is re-sealed in format 2) and
/// pushes it. The relay then serves the old format-1 copy relabelled above
/// the floor. It is refused as a downgrade by the pull, by a single and a
/// listed relay read, by a locked vault once unlocked, by a new device's
/// first pass and by a push that meets it in a conflict; and a format-1 file
/// at rest on the migrated vault does not open.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_format_1_copy_is_refused_or_migrated_on_every_read_path() {
    let log = TestLog::new("a_format_1_copy_is_refused_or_migrated_on_every_read_path");
    let (url, relay) = start_relay().await;
    let mut writer = Device::new(&url);
    writer.seal(&object(), "first");
    ok(writer.sync(SyncDirection::Push).await);
    let (_, format_1) = relay.get(&object()).expect("stored at 1");
    assert_eq!(relay_copy(&format_1).format(), ObjectFormat::Format1);
    let format_1_at_rest =
        std::fs::read(writer.vault.paths().object_file(&object())).expect("at rest");

    // Migrated: the step re-seals the format-1 object at rest.
    let mut device = writer.copy(&url);
    let step = device.vault.migrate_to_format_2().expect("the step");
    assert_eq!(step.resealed, vec![object()], "{step:?}");
    device.seal(&other_object(), "other");
    ok(device.sync(SyncDirection::Push).await);
    let (version, format_2) = relay.get(&object()).expect("stored");
    assert_eq!(version, 2);
    assert_eq!(relay_copy(&format_2).format(), ObjectFormat::Format2);
    relay.set(&object(), 3, &format_1);

    // The pull.
    let report = ok(device.sync(SyncDirection::Pull).await);
    log.line(format!("pull: {report:?}"));
    assert_eq!(report.format_downgrades, vec![object()]);
    assert!(report.pulled.is_empty(), "{report:?}");
    assert_eq!(device.local(&object()), ("first".to_string(), 2, Some(2)));
    assert_eq!(device.floor(&object()), Some(2));

    // The relay readers: a single read and a listed read.
    let mut report = SyncReport::default();
    let read = device
        .client
        .read_object(&mut device.vault, &object(), &mut report)
        .await
        .expect("read");
    log.line(format!("single read: {read:?} {report:?}"));
    assert!(read.is_none());
    assert_eq!(report.format_downgrades, vec![object()]);
    let mut report = SyncReport::default();
    let listed = device
        .client
        .read_listed_objects(&mut device.vault, |id, _| id == object(), &mut report)
        .await
        .expect("listed read");
    log.line(format!("listed read: {listed:?} {report:?}"));
    assert!(listed.is_empty());
    assert_eq!(report.format_downgrades, vec![object()]);

    // A locked vault defers the copy, and refuses it once unlocked.
    device.vault.lock();
    let report = ok(device.sync(SyncDirection::Pull).await);
    log.line(format!("locked pull: {report:?}"));
    assert_eq!(report.deferred, vec![object()]);
    assert!(report.pulled.is_empty(), "{report:?}");
    device.vault.unlock(PASSPHRASE).expect("unlock");
    let report = ok(device.sync(SyncDirection::Pull).await);
    assert_eq!(report.format_downgrades, vec![object()]);
    assert_eq!(device.local(&object()), ("first".to_string(), 2, Some(2)));

    // A new device's first pass takes format 2 and refuses the copy.
    let mut fresh = new_device_of(&device, &url);
    let report = ok(fresh.sync(SyncDirection::Pull).await);
    log.line(format!("new device: {report:?}"));
    assert!(report.took_relay_format_2, "{report:?}");
    assert_eq!(report.format_downgrades, vec![object()]);
    assert!(fresh.vault.read_sealed_object(&object()).expect("read").is_none());
    assert_eq!(fresh.floor(&object()), None);

    // A push that meets the copy in a conflict refuses it.
    device.seal(&object(), "second");
    let report = ok(device.sync(SyncDirection::Push).await);
    log.line(format!("push into the copy: {report:?}"));
    assert_eq!(report.format_downgrades, vec![object()]);
    assert_eq!(device.local(&object()).0, "second");
    let at_rest = device.vault.read_sealed_object(&object()).expect("read").expect("held");
    assert_eq!(at_rest.format(), ObjectFormat::Format2);

    // A format-1 file at rest on the migrated vault does not open.
    std::fs::write(
        device.vault.paths().object_file(&object()),
        &format_1_at_rest,
    )
    .expect("a format-1 file at rest");
    let opened = device.vault.open_object(&object());
    log.line(format!("at rest: {:?}", opened.as_ref().map(|_| "opened")));
    assert!(
        matches!(opened, Err(ah_vault::VaultError::FormatDowngrade(ref id)) if *id == object()),
        "a format-1 object at rest does not open"
    );
}

/// **Another object's copy served under this id is refused.** The relay
/// serves another object's genuine format-2 copy under this object's id, at
/// the version that copy is bound at and above this object's floor, with the
/// copy's own `id` field rewritten to match. The binding names the other
/// object, so the copy does not open under this id: refused, nothing
/// installed, the floor stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_objects_copy_served_under_this_id_is_refused() {
    let log = TestLog::new("another_objects_copy_served_under_this_id_is_refused");
    let (url, relay) = start_relay().await;
    let mut device = migrated_device(&url, "mine");
    ok(device.sync(SyncDirection::Push).await);
    device.seal(&other_object(), "other-1");
    ok(device.sync(SyncDirection::Push).await);
    device.seal(&other_object(), "other-2");
    ok(device.sync(SyncDirection::Push).await);
    let (version, other) = relay.get(&other_object()).expect("stored");
    assert_eq!(version, 2);
    let mut swapped = relay_copy(&other);
    swapped.id = object();
    let swapped = objectkind::encode(&WireObject::Personal(swapped)).expect("encode");
    relay.set(&object(), 2, &swapped);

    let report = alerted(device.sync(SyncDirection::Pull).await);
    log.line(format!("swapped copy: {report:?}"));
    assert_eq!(report.relay_integrity, vec![unauthenticated(2)]);
    assert!(report.pulled.is_empty(), "{report:?}");
    assert_eq!(device.local(&object()), ("mine".to_string(), 1, Some(1)));
    assert_eq!(device.floor(&object()), Some(1));
}

/// **A tombstone replayed at a later version is refused.** The device
/// deletes the object (a tombstone at version 2), then writes it again
/// (version 3). The relay replays the genuine tombstone copy as version 4:
/// it is bound at 2, so it does not open under 4; the object stays alive.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tombstone_replayed_at_a_later_version_is_refused() {
    let log = TestLog::new("a_tombstone_replayed_at_a_later_version_is_refused");
    let (url, relay) = start_relay().await;
    let mut device = migrated_device(&url, "alive");
    ok(device.sync(SyncDirection::Push).await);
    device
        .vault
        .seal_personal_with_id(&object(), br#"{"tombstone":true}"#)
        .expect("a tombstone");
    ok(device.sync(SyncDirection::Push).await);
    let (version, tombstone) = relay.get(&object()).expect("stored");
    assert_eq!(version, 2);
    assert_eq!(relay_copy(&tombstone).bound_version, Some(2));
    device.seal(&object(), "revived");
    ok(device.sync(SyncDirection::Push).await);
    assert_eq!(device.local(&object()), ("revived".to_string(), 3, Some(3)));

    relay.set(&object(), 4, &tombstone);
    let report = alerted(device.sync(SyncDirection::Pull).await);
    log.line(format!("replayed tombstone: {report:?}"));
    assert_eq!(report.relay_integrity, vec![unauthenticated(4)]);
    assert!(report.pulled.is_empty(), "{report:?}");
    assert_eq!(device.local(&object()), ("revived".to_string(), 3, Some(3)));
    assert_eq!(device.floor(&object()), Some(3));
}

/// A locked vault opens nothing, so it installs no pulled personal copy; it
/// pulls the copy once unlocked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_locked_vault_installs_nothing_and_pulls_once_unlocked() {
    let log = TestLog::new("a_locked_vault_installs_nothing_and_pulls_once_unlocked");
    let (url, _relay) = start_relay().await;
    let mut device = migrated_device(&url, "first");
    ok(device.sync(SyncDirection::Push).await);
    let mut other_host = device.copy(&url);
    other_host.seal(&object(), "second");
    ok(other_host.sync(SyncDirection::Push).await);

    device.vault.lock();
    let report = ok(device.sync(SyncDirection::Pull).await);
    log.line(format!("locked pull: {report:?}"));
    assert_eq!(report.deferred, vec![object()]);
    assert!(report.pulled.is_empty(), "{report:?}");
    let ledger = device.vault.read_sync_state().expect("ledger");
    let entry = ledger.get(&object()).expect("entry");
    assert_eq!((entry.version, entry.synced_version), (1, Some(1)));
    assert_eq!(device.floor(&object()), Some(1));

    device.vault.unlock(PASSPHRASE).expect("unlock");
    let report = ok(device.sync(SyncDirection::Pull).await);
    log.line(format!("unlocked pull: {report:?}"));
    assert_eq!(report.pulled, vec![object()]);
    assert_eq!(device.local(&object()), ("second".to_string(), 2, Some(2)));
}

/// The relay readers open a copy only under the relay's labels and install
/// nothing: the current copy reads; the older ciphertext relabelled with a
/// newer version is refused, by a single read and by a listed read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_relay_readers_open_only_under_the_relays_labels() {
    let log = TestLog::new("the_relay_readers_open_only_under_the_relays_labels");
    let (url, relay) = start_relay().await;
    let mut device = migrated_device(&url, "first");
    ok(device.sync(SyncDirection::Push).await);
    let (_, first) = relay.get(&object()).expect("stored at version 1");
    device.seal(&object(), "second");
    ok(device.sync(SyncDirection::Push).await);

    let mut report = SyncReport::default();
    let copy = device
        .client
        .read_object(&mut device.vault, &object(), &mut report)
        .await
        .expect("read")
        .expect("the current copy");
    assert_eq!((copy.object_id(), copy.version()), (object().as_str(), 2));
    let token: serde_json::Value = serde_json::from_slice(copy.plaintext()).expect("json");
    assert_eq!(token["token"], "second");
    assert!(report.relay_integrity.is_empty(), "{report:?}");

    relay.set(&object(), 3, &first);
    let mut report = SyncReport::default();
    let read = device
        .client
        .read_object(&mut device.vault, &object(), &mut report)
        .await
        .expect("read");
    log.line(format!(
        "single read of a relabelled copy: {read:?} {report:?}"
    ));
    assert!(read.is_none());
    assert_eq!(report.relay_integrity, vec![unauthenticated(3)]);

    let mut report = SyncReport::default();
    let listed = device
        .client
        .read_listed_objects(&mut device.vault, |_, _| true, &mut report)
        .await
        .expect("listed read");
    log.line(format!(
        "listed read of a relabelled copy: {listed:?} {report:?}"
    ));
    assert!(listed.is_empty());
    assert_eq!(report.relay_integrity, vec![unauthenticated(3)]);

    assert_eq!(device.local(&object()), ("second".to_string(), 2, Some(2)));
    assert_eq!(device.floor(&object()), Some(2), "a reader writes no floor");
}

/// **The relay readers honour the floors**, in format 1 too (a vault that has
/// not migrated, as most are): the listed read returns only what `wanted`
/// selects; once the relay acknowledged version 2, a copy rolled back to
/// version 1 and a copy the relay no longer holds are refused, by a single
/// read and by a listed read, with the alerts a pull records; and the local
/// copy and the floor stay.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_relay_readers_refuse_a_copy_below_the_floor_or_missing() {
    let log = TestLog::new("the_relay_readers_refuse_a_copy_below_the_floor_or_missing");
    let (url, relay) = start_relay().await;
    let mut device = Device::new(&url);
    device.seal(&object(), "first");
    ok(device.sync(SyncDirection::Push).await);
    let (_, first) = relay.get(&object()).expect("stored at version 1");
    device.seal(&object(), "second");
    device.seal(&other_object(), "other");
    ok(device.sync(SyncDirection::Push).await);
    assert_eq!(device.floor(&object()), Some(2));

    let mut report = SyncReport::default();
    let selected = device
        .client
        .read_listed_objects(
            &mut device.vault,
            |id, listed| id == object() && listed == 2,
            &mut report,
        )
        .await
        .expect("listed read");
    let read: Vec<_> = selected.iter().map(|copy| (copy.object_id(), copy.version())).collect();
    assert_eq!(read, vec![(object().as_str(), 2)], "{report:?}");
    assert!(report.relay_integrity.is_empty(), "{report:?}");

    relay.set(&object(), 1, &first);
    let mut report = SyncReport::default();
    let single = device
        .client
        .read_object(&mut device.vault, &object(), &mut report)
        .await
        .expect("read");
    log.line(format!(
        "single read below the floor: {single:?} {report:?}"
    ));
    assert!(single.is_none());
    assert_eq!(report.relay_integrity, vec![rollback(2, 1)]);
    let mut report = SyncReport::default();
    let listed = device
        .client
        .read_listed_objects(&mut device.vault, |_, _| true, &mut report)
        .await
        .expect("listed read");
    log.line(format!(
        "listed read below the floor: {listed:?} {report:?}"
    ));
    let read: Vec<_> = listed.iter().map(|copy| copy.object_id()).collect();
    assert_eq!(read, vec![other_object().as_str()], "only the honest copy");
    assert_eq!(report.relay_integrity, vec![rollback(2, 1)]);

    relay.remove(&object());
    let mut report = SyncReport::default();
    let single = device
        .client
        .read_object(&mut device.vault, &object(), &mut report)
        .await
        .expect("read");
    log.line(format!(
        "single read of a missing copy: {single:?} {report:?}"
    ));
    assert!(single.is_none());
    assert_eq!(report.relay_integrity, vec![missing(2)]);
    let mut report = SyncReport::default();
    let listed = device
        .client
        .read_listed_objects(&mut device.vault, |id, _| id == object(), &mut report)
        .await
        .expect("listed read");
    log.line(format!(
        "listed read of a missing copy: {listed:?} {report:?}"
    ));
    assert!(listed.is_empty());
    assert_eq!(report.relay_integrity, vec![missing(2)]);

    assert_eq!(device.local(&object()), ("second".to_string(), 2, Some(2)));
    assert_eq!(device.floor(&object()), Some(2), "a reader writes no floor");
}

/// A shared object's wire body for `id`, naming `team`, a team no device of
/// these tests knows: what a relay can make up, since the kind is its tag.
fn shared_body(id: &str, team: &str) -> String {
    let shared: ah_vault::SharedObject = serde_json::from_value(serde_json::json!({
        "version": 1,
        "id": id,
        "team_id": team,
        "team_key_epoch": 1,
        "wrapped_dek": "00",
        "sealed_secret": "00",
    }))
    .expect("a shared object");
    objectkind::encode(&WireObject::Shared(shared)).expect("encode")
}

/// **A shared copy no refresher can vouch for is rejected, not fatal.** The
/// relay serves a signed-looking shared copy naming a team the device knows,
/// which designated no refresher for the id and no default one. The copy is
/// rejected like an unsigned one; the pass goes on and pulls the device's
/// other objects. Before, the verification error ended the pull pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shared_copy_no_refresher_vouches_for_is_rejected() {
    let log = TestLog::new("a_shared_copy_no_refresher_vouches_for_is_rejected");
    let (url, relay) = start_relay().await;
    let mut writer = Device::new(&url);
    writer.seal(&object(), "first");
    ok(writer.sync(SyncDirection::Push).await);
    let mut device = writer.copy(&url);
    let members = vec![(
        "me".to_string(),
        device.vault.identity_x25519_public().expect("key"),
    )];
    device.vault.create_team("eng", &members).expect("a team without a refresher");
    writer.seal(&object(), "second");
    ok(writer.sync(SyncDirection::Push).await);
    let signed: ah_vault::SharedObject = serde_json::from_value(serde_json::json!({
        "version": 1,
        "id": other_object(),
        "team_id": "eng",
        "team_key_epoch": 1,
        "wrapped_dek": "00",
        "sealed_secret": "00",
        "provenance": {
            "signer_id": "me",
            "version": 1,
            "timestamp": 1,
            "signature": "00".repeat(64),
        },
    }))
    .expect("a signed shared object");
    let body = objectkind::encode(&WireObject::Shared(signed)).expect("encode");
    relay.set(&other_object(), 1, &body);

    let report = ok(device.sync(SyncDirection::Pull).await);
    log.line(format!("the pass: {report:?}"));
    assert_eq!(report.rejected, vec![other_object()]);
    assert_eq!(report.pulled, vec![object()], "the pass goes on");
    assert!(device.vault.read_object(&other_object()).expect("read").is_none());
    assert_eq!(device.floor(&other_object()), None);
}

/// **The relay's tag never changes an object's kind.** The relay serves a
/// personal object's id as a shared object (`{"kind":"shared"}`) naming a
/// team the device does not know. It is refused as a copy that does not open
/// under the reader's labels on a pull, on a push that meets it in a
/// conflict, and on a reader; the local copy and its floor stay, and nothing
/// is pushed over it. A shared copy of an object the device does not hold,
/// naming a team it does not know, is deferred rather than installed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shared_tag_never_replaces_a_personal_object() {
    let log = TestLog::new("a_shared_tag_never_replaces_a_personal_object");
    let (url, relay) = start_relay().await;
    let mut device = Device::new(&url);
    device.seal(&object(), "mine");
    ok(device.sync(SyncDirection::Push).await);
    relay.set(&object(), 2, &shared_body(&object(), "strangers"));

    let outcome = device.sync(SyncDirection::Pull).await;
    log.line(format!("pull of the shared tag: {outcome:?}"));
    let report = alerted(outcome);
    assert_eq!(report.relay_integrity, vec![unauthenticated(2)]);
    assert!(report.pulled.is_empty(), "{report:?}");
    assert!(
        report.deferred.is_empty(),
        "refused, not deferred: {report:?}"
    );
    assert_eq!(device.local(&object()), ("mine".to_string(), 1, Some(1)));
    assert_eq!(device.floor(&object()), Some(1), "the floor stays");

    device.seal(&object(), "mine again");
    let outcome = device.sync(SyncDirection::Push).await;
    log.line(format!("push meeting the shared tag: {outcome:?}"));
    let report = alerted(outcome);
    assert_eq!(report.relay_integrity, vec![unauthenticated(2)]);
    assert!(report.pushed.is_empty(), "{report:?}");
    assert_eq!(
        device.local(&object()),
        ("mine again".to_string(), 2, Some(1))
    );
    assert_eq!(device.floor(&object()), Some(1));
    let (version, _) = relay.get(&object()).expect("stored");
    assert_eq!(version, 2, "nothing was pushed over it");

    let mut report = SyncReport::default();
    let read = device
        .client
        .read_object(&mut device.vault, &object(), &mut report)
        .await
        .expect("the read");
    log.line(format!("reader: {report:?}"));
    assert!(read.is_none());
    assert_eq!(report.relay_integrity, vec![unauthenticated(2)]);

    relay.set(
        &other_object(),
        1,
        &shared_body(&other_object(), "strangers"),
    );
    let outcome = device.sync(SyncDirection::Pull).await;
    log.line(format!(
        "pull of a shared copy naming an unknown team: {outcome:?}"
    ));
    // The listing names the personal object at the version the local write
    // holds, so this pass does not fetch it again.
    let report = ok(outcome);
    assert_eq!(report.deferred, vec![other_object()]);
    assert!(report.pulled.is_empty(), "{report:?}");
    assert!(
        device.vault.read_object(&other_object()).expect("read").is_none(),
        "nothing is installed until the team verifies it"
    );
    assert_eq!(device.floor(&other_object()), None);
}

/// **A lagging device certifies nothing a relay fed it.** Device A migrates
/// the vault and pushes `object()` at 3 in format 2. The relay serves the
/// lagging device B, which never migrated, A's old format-1 copy of version
/// 1 relabelled as 3 (format 1 binds nothing, so B installs it), and then a
/// format-2 copy of another object, which pauses B's sync. B's user runs the
/// step: it leaves the relay-fed object in format 1 for the relay's format-2
/// copy instead of certifying it, and B pushes none of it. B's next pass
/// fetches the object again at the version it holds, refuses the old copy
/// as a downgrade while the relay still serves it, and installs A's format-2
/// copy once the relay serves that.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lagging_device_certifies_nothing_a_relay_fed_it() {
    let log = TestLog::new("a_lagging_device_certifies_nothing_a_relay_fed_it");
    let (url, relay) = start_relay().await;
    let mut a = Device::new(&url);
    a.seal(&object(), "first");
    ok(a.sync(SyncDirection::Push).await);
    let (_, old) = relay.get(&object()).expect("stored");
    let mut b = a.copy(&url);
    a.seal(&object(), "second");
    a.seal(&other_object(), "other");
    ok(a.sync(SyncDirection::Push).await);
    let migration = a.vault.migrate_to_format_2().expect("A's step");
    log.line(format!("A's step: {migration:?}"));
    ok(a.sync(SyncDirection::Push).await);
    let (version, genuine) = relay.get(&object()).expect("stored");
    assert_eq!(version, 3);
    assert_eq!(relay_copy(&genuine).format(), ObjectFormat::Format2);
    let (other_version, other_copy) = relay.get(&other_object()).expect("stored");

    relay.set(&object(), 3, &old);
    relay.remove(&other_object());
    let report = ok(b.sync(SyncDirection::Pull).await);
    log.line(format!("B is fed the old copy as 3: {report:?}"));
    assert_eq!(report.pulled, vec![object()]);
    assert_eq!(b.local(&object()), ("first".to_string(), 3, Some(3)));
    relay.set(&other_object(), other_version, &other_copy);
    let report = ok(b.sync(SyncDirection::Pull).await);
    log.line(format!("B meets a format-2 copy: {report:?}"));
    assert_eq!(report.migration_required, Some(other_object()));

    let migration = b.vault.migrate_to_format_2().expect("B's step");
    log.line(format!("B's step: {migration:?}"));
    assert_eq!(migration.left_for_relay, vec![object()]);
    assert!(migration.resealed.is_empty(), "{migration:?}");
    let at_rest = b.vault.read_sealed_object(&object()).expect("read").expect("held");
    assert_eq!(at_rest.format(), ObjectFormat::Format1, "not certified");

    let puts = relay.puts();
    let report = ok(b.sync(SyncDirection::Both).await);
    log.line(format!(
        "B's pass while the relay serves the old copy: {report:?}"
    ));
    assert_eq!(report.format_downgrades, vec![object()]);
    assert!(report.pushed.is_empty(), "{report:?}");
    assert_eq!(relay.puts(), puts, "B pushes nothing");
    assert_eq!(relay.get(&object()).expect("stored"), (3, old.clone()));
    let at_rest = b.vault.read_sealed_object(&object()).expect("read").expect("held");
    assert_eq!(
        at_rest.format(),
        ObjectFormat::Format1,
        "still not certified"
    );

    relay.set(&object(), 3, &genuine);
    let report = ok(b.sync(SyncDirection::Both).await);
    log.line(format!(
        "B's pass once the relay serves A's copy: {report:?}"
    ));
    assert_eq!(report.pulled, vec![object()]);
    assert!(report.pushed.is_empty(), "{report:?}");
    assert_eq!(b.local(&object()), ("second".to_string(), 3, Some(3)));
    let at_rest = b.vault.read_sealed_object(&object()).expect("read").expect("held");
    assert_eq!(
        (at_rest.format(), at_rest.bound_version),
        (ObjectFormat::Format2, Some(3))
    );
    assert_eq!(relay.puts(), puts, "B still pushed nothing");
}

/// **A lagging device's re-seal of what a relay fed it is not its own
/// write.** As in `a_lagging_device_certifies_nothing_a_relay_fed_it`, the
/// relay feeds the lagging device B A's old format-1 copy relabelled as 3,
/// then pauses it. B then seals the object again with the content it holds
/// (a snapshot written back unchanged, as a publish does), a write no relay
/// acknowledged. B's step still leaves the object for the relay, B pushes
/// none of it, and B installs A's format-2 copy at the version the relay
/// acknowledged once the relay serves it, below B's unacknowledged write.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lagging_devices_reseal_of_relay_content_is_not_its_own_write() {
    let log = TestLog::new("a_lagging_devices_reseal_of_relay_content_is_not_its_own_write");
    let (url, relay) = start_relay().await;
    let mut a = Device::new(&url);
    a.seal(&object(), "first");
    ok(a.sync(SyncDirection::Push).await);
    let (_, old) = relay.get(&object()).expect("stored");
    let mut b = a.copy(&url);
    a.seal(&object(), "second");
    a.seal(&other_object(), "other");
    ok(a.sync(SyncDirection::Push).await);
    a.vault.migrate_to_format_2().expect("A's step");
    ok(a.sync(SyncDirection::Push).await);
    let (version, genuine) = relay.get(&object()).expect("stored");
    assert_eq!(version, 3);
    let (other_version, other_copy) = relay.get(&other_object()).expect("stored");

    relay.set(&object(), 3, &old);
    relay.remove(&other_object());
    let report = ok(b.sync(SyncDirection::Pull).await);
    log.line(format!("B is fed the old copy as 3: {report:?}"));
    assert_eq!(b.local(&object()), ("first".to_string(), 3, Some(3)));
    relay.set(&other_object(), other_version, &other_copy);
    let report = ok(b.sync(SyncDirection::Pull).await);
    log.line(format!("B meets a format-2 copy: {report:?}"));
    assert_eq!(report.migration_required, Some(other_object()));

    b.seal(&object(), "first");
    assert_eq!(b.local(&object()), ("first".to_string(), 4, Some(3)));
    let migration = b.vault.migrate_to_format_2().expect("B's step");
    log.line(format!("B's step: {migration:?}"));
    assert_eq!(migration.left_for_relay, vec![object()]);
    assert!(migration.resealed.is_empty(), "{migration:?}");
    let at_rest = b.vault.read_sealed_object(&object()).expect("read").expect("held");
    assert_eq!(at_rest.format(), ObjectFormat::Format1, "not certified");

    let puts = relay.puts();
    let report = ok(b.sync(SyncDirection::Both).await);
    log.line(format!(
        "B's pass while the relay serves the old copy: {report:?}"
    ));
    assert!(report.pushed.is_empty(), "{report:?}");
    assert_eq!(relay.puts(), puts, "B pushes nothing");
    assert_eq!(relay.get(&object()).expect("stored"), (3, old.clone()));

    relay.set(&object(), 3, &genuine);
    let report = ok(b.sync(SyncDirection::Both).await);
    log.line(format!(
        "B's pass once the relay serves A's copy: {report:?}"
    ));
    assert_eq!(report.pulled, vec![object()]);
    assert_eq!(b.local(&object()), ("second".to_string(), 3, Some(3)));
    let at_rest = b.vault.read_sealed_object(&object()).expect("read").expect("held");
    assert_eq!(
        (at_rest.format(), at_rest.bound_version),
        (ObjectFormat::Format2, Some(3))
    );
    assert_eq!(relay.puts(), puts, "B still pushed nothing");
}

/// **A relay loss never lowers the ledger.** A migrated device pushes its
/// object at 1, 2 and 3; the relay loses it, and the device's user accepts
/// the loss. The next push walks the relay's counter back up to 3 (each copy
/// re-bound to its version, each with the current content), so the ledger
/// stays at 3 and the floor returns to 3: the old genuine copy of version 2,
/// bound at 2, which the relay kept, is then below the floor and refused.
/// Before, the push restored the copy at version 1 and lowered the ledger to
/// 1, and that old copy installed. A relay restored from a backup that holds
/// the old copy of 2 meets the next push in a conflict: the old copy is not
/// installed, and the device's newer copy is stored above the acknowledged
/// version.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relay_loss_never_lowers_the_ledger() {
    let log = TestLog::new("a_relay_loss_never_lowers_the_ledger");
    let (url, relay) = start_relay().await;
    let mut device = Device::new(&url);
    device.seal_refreshed(&object(), "first", "2026-01-01T00:00:00Z");
    device.vault.migrate_to_format_2().expect("the migration step");
    ok(device.sync(SyncDirection::Push).await);
    device.seal_refreshed(&object(), "second", "2026-02-01T00:00:00Z");
    ok(device.sync(SyncDirection::Push).await);
    let (two, old_two) = relay.get(&object()).expect("stored");
    assert_eq!(two, 2);
    device.seal_refreshed(&object(), "third", "2026-03-01T00:00:00Z");
    ok(device.sync(SyncDirection::Push).await);
    assert_eq!(device.local(&object()), ("third".to_string(), 3, Some(3)));

    relay.remove(&object());
    let report = alerted(device.sync(SyncDirection::Both).await);
    assert_eq!(report.relay_integrity, vec![missing(3)]);
    device
        .client
        .accept_relay_loss(&device.vault, &[object()])
        .expect("accept the loss");

    let report = ok(device.sync(SyncDirection::Both).await);
    log.line(format!("pass after the accepted loss: {report:?}"));
    assert_eq!(report.pushed, vec![object()]);
    assert!(report.relay_integrity.is_empty(), "{report:?}");
    assert_eq!(
        device.local(&object()),
        ("third".to_string(), 3, Some(3)),
        "the ledger never goes back"
    );
    assert_eq!(device.floor(&object()), Some(3));
    let (version, hex) = relay.get(&object()).expect("stored");
    assert_eq!((version, relay_copy(&hex).bound_version), (3, Some(3)));

    relay.set(&object(), 2, &old_two);
    let report = alerted(device.sync(SyncDirection::Pull).await);
    log.line(format!("the old copy of 2 served after it: {report:?}"));
    assert_eq!(report.relay_integrity, vec![rollback(3, 2)]);
    assert!(report.pulled.is_empty(), "{report:?}");
    assert_eq!(device.local(&object()), ("third".to_string(), 3, Some(3)));

    device
        .client
        .accept_relay_loss(&device.vault, &[object()])
        .expect("accept the relay as restored");
    device.seal_refreshed(&object(), "fourth", "2026-04-01T00:00:00Z");
    let report = ok(device.sync(SyncDirection::Both).await);
    log.line(format!("pass over the restored backup: {report:?}"));
    assert!(
        report.pulled.is_empty(),
        "the old copy is not installed: {report:?}"
    );
    assert_eq!(report.pushed, vec![object()]);
    assert_eq!(device.local(&object()), ("fourth".to_string(), 4, Some(4)));
    assert_eq!(device.floor(&object()), Some(4));
    let (version, hex) = relay.get(&object()).expect("stored");
    assert_eq!((version, relay_copy(&hex).bound_version), (4, Some(4)));

    relay.set(&object(), 3, &old_two);
    let report = alerted(device.sync(SyncDirection::Pull).await);
    assert_eq!(report.relay_integrity, vec![rollback(4, 3)]);
    assert_eq!(device.local(&object()), ("fourth".to_string(), 4, Some(4)));
}

/// **The counter walk is bounded per pass.** After an accepted loss of an
/// object the ledger acknowledged at 5, a client whose walk budget is 2 puts
/// per pass walks the relay's counter two versions per pass, keeping the
/// floor it raised and reporting the object as pending, while the same pass
/// pushes the device's other write; the third pass reaches 5 and the object
/// is uploaded with the ledger unchanged. A ledger a relay inflated (format 1
/// binds no version) can therefore keep one object pending, never a pass
/// running.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_counter_walk_is_bounded_per_pass() {
    let log = TestLog::new("a_counter_walk_is_bounded_per_pass");
    let (url, relay) = start_relay().await;
    let mut device = migrated_device(&url, "1");
    device.client = client(&url).with_walk_budget(2);
    ok(device.sync(SyncDirection::Push).await);
    for token in ["2", "3", "4", "5"] {
        device.seal(&object(), token);
        ok(device.sync(SyncDirection::Push).await);
    }
    device.seal(&other_object(), "other");
    ok(device.sync(SyncDirection::Push).await);
    assert_eq!(device.local(&object()), ("5".to_string(), 5, Some(5)));

    relay.remove(&object());
    let report = alerted(device.sync(SyncDirection::Both).await);
    assert_eq!(report.relay_integrity, vec![missing(5)]);
    device
        .client
        .accept_relay_loss(&device.vault, &[object()])
        .expect("accept the loss");
    device.seal(&other_object(), "other-2");

    let puts = relay.puts();
    let report = ok(device.sync(SyncDirection::Both).await);
    log.line(format!("first pass: {report:?}"));
    assert_eq!(report.walk_puts, 2);
    assert_eq!(report.walk_pending, vec![object()]);
    assert_eq!(report.pushed, vec![other_object()], "the pass goes on");
    assert_eq!(relay.puts(), puts + 3);
    assert_eq!(device.floor(&object()), Some(2));
    assert_eq!(device.local(&object()), ("5".to_string(), 5, Some(5)));

    let report = ok(device.sync(SyncDirection::Both).await);
    log.line(format!("second pass: {report:?}"));
    assert_eq!(report.walk_puts, 2);
    assert_eq!(report.walk_pending, vec![object()]);
    assert_eq!(device.floor(&object()), Some(4));

    let report = ok(device.sync(SyncDirection::Both).await);
    log.line(format!("third pass: {report:?}"));
    assert_eq!(report.walk_puts, 1);
    assert!(report.walk_pending.is_empty(), "{report:?}");
    assert_eq!(report.pushed, vec![object()]);
    assert_eq!(device.floor(&object()), Some(5));
    assert_eq!(device.local(&object()), ("5".to_string(), 5, Some(5)));
    let (version, hex) = relay.get(&object()).expect("stored");
    assert_eq!((version, relay_copy(&hex).bound_version), (5, Some(5)));
}

/// **A walk step the relay acknowledges at another version stops the walk.**
/// After an accepted loss of an object the ledger acknowledged at 3, a relay
/// that answers the walk's first put with another version gets a relay
/// integrity alert; the walk stops there, records no floor the relay did not
/// acknowledge, and leaves the ledger at 3. Once the relay answers honestly,
/// the next pass walks on from the version it stored and uploads the object.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_misacknowledged_walk_step_stops_the_walk() {
    let log = TestLog::new("a_misacknowledged_walk_step_stops_the_walk");
    let (url, relay) = start_relay().await;
    let mut device = migrated_device(&url, "1");
    ok(device.sync(SyncDirection::Push).await);
    for token in ["2", "3"] {
        device.seal(&object(), token);
        ok(device.sync(SyncDirection::Push).await);
    }
    assert_eq!(device.local(&object()), ("3".to_string(), 3, Some(3)));
    relay.remove(&object());
    alerted(device.sync(SyncDirection::Both).await);
    device
        .client
        .accept_relay_loss(&device.vault, &[object()])
        .expect("accept the loss");

    relay.acknowledge_puts_as(Some(7));
    let report = alerted(device.sync(SyncDirection::Both).await);
    log.line(format!("misacknowledged pass: {report:?}"));
    assert_eq!(report.relay_integrity, vec![misacknowledged(1, 7)]);
    assert_eq!(report.walk_puts, 1, "the walk stops at the alert");
    assert!(report.pushed.is_empty(), "{report:?}");
    assert_eq!(device.floor(&object()), None, "no floor from a lie");
    assert_eq!(device.local(&object()), ("3".to_string(), 3, Some(3)));

    relay.acknowledge_puts_as(None);
    let report = ok(device.sync(SyncDirection::Both).await);
    log.line(format!("honest pass: {report:?}"));
    assert!(report.relay_integrity.is_empty(), "{report:?}");
    assert_eq!(report.pushed, vec![object()]);
    assert_eq!(device.floor(&object()), Some(3));
    assert_eq!(device.local(&object()), ("3".to_string(), 3, Some(3)));
    let (version, hex) = relay.get(&object()).expect("stored");
    assert_eq!((version, relay_copy(&hex).bound_version), (3, Some(3)));
}

/// **A remote copy that vanishes during a conflict is a relay deletion.** A
/// push the relay refuses as stale, whose remote copy the relay then no
/// longer serves, is refused with a relay integrity alert: the device's copy
/// is not uploaded over it at version 1, its floor and ledger stay, and the
/// device keeps its own content.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_remote_copy_that_vanishes_during_a_conflict_is_refused() {
    let log = TestLog::new("a_remote_copy_that_vanishes_during_a_conflict_is_refused");
    let (url, relay) = start_relay().await;
    let mut device = migrated_device(&url, "1");
    ok(device.sync(SyncDirection::Push).await);
    let (_, first) = relay.get(&object()).expect("stored");
    relay.set(&object(), 2, &first);
    relay.serve(&object(), None);
    device.seal(&object(), "2");
    let puts = relay.puts();
    let report = alerted(device.sync(SyncDirection::Push).await);
    log.line(format!("conflict pass: {report:?}"));
    assert_eq!(report.relay_integrity, vec![missing(1)]);
    assert_eq!(report.conflicts, vec![object()]);
    assert!(report.pushed.is_empty(), "{report:?}");
    assert_eq!(relay.puts(), puts + 1, "only the refused put");
    assert_eq!(device.floor(&object()), Some(1));
    assert_eq!(device.local(&object()), ("2".to_string(), 2, Some(1)));
}

/// **A format-2 remote copy below the ledger that wins is taken as relay
/// content, above the acknowledged version.** After an accepted loss, the
/// relay holds a copy another device of the vault stored below the version
/// this device's ledger acknowledged (3), bound at the version it is stored
/// at, with content fresher than this device's. The conflict takes the
/// copy's content as a local
/// write, stored above 3, so the relay's version never becomes the
/// device's; and the vault records the object as relay content, so a
/// migration step would not certify it as the device's own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_format_2_remote_copy_below_the_ledger_that_wins_is_relay_content() {
    let log = TestLog::new("a_format_2_remote_copy_below_the_ledger_that_wins_is_relay_content");
    let (url, relay) = start_relay().await;
    let mut device = Device::new(&url);
    device.seal_refreshed(&object(), "first", "2026-01-01T00:00:00Z");
    device.vault.migrate_to_format_2().expect("the migration step");
    ok(device.sync(SyncDirection::Push).await);
    let mut other = device.copy(&url);
    for (token, at) in [
        ("second", "2026-02-01T00:00:00Z"),
        ("third", "2026-03-01T00:00:00Z"),
    ] {
        device.seal_refreshed(&object(), token, at);
        ok(device.sync(SyncDirection::Push).await);
    }
    assert_eq!(device.local(&object()), ("third".to_string(), 3, Some(3)));

    relay.remove(&object());
    alerted(device.sync(SyncDirection::Both).await);
    device
        .client
        .accept_relay_loss(&device.vault, &[object()])
        .expect("accept the loss");
    other.client = client(&url).with_walk_budget(1);
    other
        .client
        .accept_relay_loss(&other.vault, &[object()])
        .expect("the other device accepts the loss");
    other.seal_refreshed(&object(), "fresh", "2026-05-01T00:00:00Z");
    let report = ok(other.sync(SyncDirection::Push).await);
    log.line(format!("the other device's pass: {report:?}"));
    let (below, hex) = relay.get(&object()).expect("stored");
    assert!(below < 3, "stored below the acknowledged version: {below}");
    assert_eq!(relay_copy(&hex).bound_version, Some(below as u64));

    let report = ok(device.sync(SyncDirection::Both).await);
    log.line(format!("conflict pass: {report:?}"));
    assert!(report.relay_integrity.is_empty(), "{report:?}");
    assert_eq!(report.conflicts, vec![object()]);
    assert_eq!(report.pulled, vec![object()], "the remote content won");
    assert_eq!(
        device.local(&object()),
        ("fresh".to_string(), 4, Some(4)),
        "stored above the acknowledged version"
    );
    assert_eq!(device.floor(&object()), Some(4));
    let (version, hex) = relay.get(&object()).expect("stored");
    assert_eq!((version, relay_copy(&hex).bound_version), (4, Some(4)));
    assert!(
        device.vault.relay_content().expect("record").contains(&object()),
        "the content came from the relay"
    );
}
