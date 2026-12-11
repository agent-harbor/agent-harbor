// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Format 2 in the vault (`specs/Platform-Login-and-Credential-Sync.md` §
//! "Object binding"): a personal object binds the vault's id, its object id,
//! its version and its tombstone flag, so a copy opens only under the labels
//! it was bound to.
//!
//! - A vault stays in format 1 until its user runs the migration step, which
//!   re-seals each object at rest bound at its ledger version + 1, refuses a
//!   payload stored under another object's id, and round-trips.
//! - Objects that never sync (session credentials, payment methods) are bound
//!   at version 0, which no relay object has, and stay out of the ledger.
//! - A copy relabelled with another version, moved to another object id, or a
//!   tombstone replayed at a later version does not open; a format-1 copy on
//!   a migrated vault is a downgrade; an older format-2 file at rest is
//!   refused.
//! - A push re-binds the DEK wrap to the relay's version (the payload stays),
//!   and records the re-bound file only once acknowledged; a locked vault
//!   pushes only the copies already bound at the version presented.
//! - Only a device that holds nothing takes the vault's format from a relay.
//! - A UMK rotation keeps format-2 objects opening and the marker migrated.
//!
//! No mocks: the real vault on a real temporary directory.

#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

use std::io::Write as _;
use std::path::PathBuf;

use ah_vault::{
    ObjectFormat, SealedObject, Vault, VaultError, generate_device, new_enrollment_request,
};
use ah_vault_crypto::CryptoError;
use ah_vault_crypto::vault_format::MarkerVerdict;

const PASSPHRASE: &str = "format-2-objects-passphrase";

/// A per-test log; its path and size are printed when the test fails.
struct TestLog {
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-vault-format2-test-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        std::fs::write(&path, format!("test {name}\n")).expect("write log");
        Self { path }
    }

    fn line(&self, text: impl AsRef<str>) {
        let mut file = std::fs::OpenOptions::new().append(true).open(&self.path).expect("open");
        writeln!(file, "{}", text.as_ref()).expect("append");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

fn work() -> String {
    ah_vault::object_id("work", "claude")
}

fn home() -> String {
    ah_vault::object_id("home", "codex")
}

fn token(value: &str) -> Vec<u8> {
    serde_json::json!({ "token": value }).to_string().into_bytes()
}

/// A new, unlocked vault in `dir`.
fn vault_in(dir: &tempfile::TempDir) -> Vault {
    let mut vault = Vault::open(dir.path().join("credentials"));
    vault.create(PASSPHRASE).expect("create the vault");
    vault.unlock(PASSPHRASE).expect("unlock the vault");
    vault
}

fn file(vault: &Vault, id: &str) -> SealedObject {
    vault.read_sealed_object(id).expect("read").expect("an object file")
}

fn ledger(vault: &Vault, id: &str) -> (u64, Option<u64>) {
    let state = vault.read_sync_state().expect("ledger");
    let entry = state.get(id).expect("a ledger entry");
    (entry.version, entry.synced_version)
}

fn is_decryption_failure(result: &Result<Vec<u8>, VaultError>) -> bool {
    matches!(result, Err(VaultError::Crypto(CryptoError::Decryption)))
}

/// A vault whose `work` object the relay acknowledged at 4, with a second
/// object `home` written once and never synced, migrated to format 2.
fn migrated_vault(dir: &tempfile::TempDir, log: &TestLog) -> Vault {
    let mut vault = vault_in(dir);
    vault.seal_personal_with_id(&work(), &token("work-1")).expect("seal work");
    vault.set_object_version(&work(), 4).expect("acknowledged at 4");
    vault.seal_personal_with_id(&home(), &token("home-1")).expect("seal home");
    let migration = vault.migrate_to_format_2().expect("the migration step");
    log.line(format!("migration: {migration:?}"));
    vault
}

/// The vault writes format 1 until its user runs the migration step: a
/// release with format 2 changes nothing on its own.
#[test]
fn a_vault_stays_in_format_1_until_its_user_runs_the_step() {
    let log = TestLog::new("a_vault_stays_in_format_1_until_its_user_runs_the_step");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut vault = vault_in(&dir);
    vault.seal_personal_with_id(&work(), &token("work-1")).expect("seal");
    let sealed = file(&vault, &work());
    log.line(format!(
        "format {:?}, bound {:?}",
        sealed.format(),
        sealed.bound_version
    ));
    assert_eq!(sealed.format(), ObjectFormat::Format1);
    assert_eq!(sealed.bound_version, None);
    assert_eq!(
        vault.object_format_verdict().expect("verdict"),
        MarkerVerdict::NotMigrated
    );
    assert_eq!(vault.open_object(&work()).expect("open"), token("work-1"));
}

/// The migration step binds each object at its ledger version + 1, records
/// that as a write to push, completes the marker, and every object still
/// opens to the same payload. It runs once: a migrated vault refuses it.
#[test]
fn the_step_binds_each_object_at_its_next_version_and_round_trips() {
    let log = TestLog::new("the_step_binds_each_object_at_its_next_version_and_round_trips");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut vault = vault_in(&dir);
    vault.seal_personal_with_id(&work(), &token("work-1")).expect("seal work");
    vault.set_object_version(&work(), 4).expect("acknowledged at 4");
    vault.seal_personal_with_id(&home(), &token("home-1")).expect("seal home");
    // A registry payload stored under another account's object id: the step
    // must not certify it.
    let misfiled = ah_vault::object_id("misfiled", "claude");
    let foreign = serde_json::json!({
        "format": "ah-registry-credential/v1",
        "account": { "name": "work", "agent": "Claude" },
        "credential": {},
    });
    vault
        .seal_personal_with_id(&misfiled, foreign.to_string().as_bytes())
        .expect("seal the misfiled payload");

    let migration = vault.migrate_to_format_2().expect("the migration step");
    log.line(format!("migration: {migration:?}"));
    assert_eq!(migration.resealed, vec![home(), work()]);
    assert_eq!(
        migration.refused.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
        vec![misfiled.clone()]
    );
    assert_eq!(file(&vault, &misfiled).format(), ObjectFormat::Format1);

    let work_file = file(&vault, &work());
    assert_eq!(work_file.format(), ObjectFormat::Format2);
    assert_eq!(work_file.bound_version, Some(5), "ledger version 4 + 1");
    assert_eq!(
        ledger(&vault, &work()),
        (5, Some(4)),
        "a write the next pass pushes"
    );
    assert_eq!(file(&vault, &home()).bound_version, Some(2));
    assert_eq!(ledger(&vault, &home()), (2, None));
    assert_eq!(
        vault.object_format_verdict().expect("verdict"),
        MarkerVerdict::Migrated
    );
    assert_eq!(
        vault.open_object(&work()).expect("open work"),
        token("work-1")
    );
    assert_eq!(
        vault.open_object(&home()).expect("open home"),
        token("home-1")
    );

    // A write after the step is format 2, bound at the next ledger version.
    vault.seal_personal_with_id(&work(), &token("work-2")).expect("seal again");
    assert_eq!(file(&vault, &work()).bound_version, Some(6));
    assert_eq!(ledger(&vault, &work()), (6, Some(4)));
    assert_eq!(vault.open_object(&work()).expect("open"), token("work-2"));

    assert!(
        vault.migrate_to_format_2().is_err(),
        "the step runs only on a vault not migrated"
    );
}

/// Objects that never sync (a session credential, a payment method) are bound
/// at version 0 and stay out of the ledger: the migration step re-seals one
/// written before it, and one written after it is sealed in format 2 at 0.
/// Each opens, and none can be installed as a relay's copy: no relay object
/// has version 0, and under any other version the copy does not open.
#[test]
fn local_only_objects_are_bound_at_version_0_and_never_installed_from_a_relay() {
    let log =
        TestLog::new("local_only_objects_are_bound_at_version_0_and_never_installed_from_a_relay");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut vault = vault_in(&dir);
    let before = vault
        .seal_session_credential("before", &token("session-1"))
        .expect("seal a session credential");
    let migration = vault.migrate_to_format_2().expect("the migration step");
    log.line(format!("migration: {migration:?}"));
    assert_eq!(migration.resealed, vec![before.clone()]);
    let after = vault
        .seal_session_credential("after", &token("session-2"))
        .expect("seal a session credential after the step");
    let card = vault
        .seal_payment_method("card", &token("card-1"))
        .expect("seal a payment method after the step");

    for (id, payload) in [
        (&before, token("session-1")),
        (&after, token("session-2")),
        (&card, token("card-1")),
    ] {
        let sealed = file(&vault, id);
        log.line(format!(
            "{id}: format {:?}, bound {:?}",
            sealed.format(),
            sealed.bound_version
        ));
        assert_eq!(
            (sealed.format(), sealed.bound_version),
            (ObjectFormat::Format2, Some(0)),
            "{id}"
        );
        assert!(
            vault.read_sync_state().expect("ledger").get(id).is_none(),
            "{id} stays out of the ledger"
        );
        assert_eq!(vault.open_object(id).expect("open"), payload, "{id}");
        for version in [0, 1, 2] {
            let served = vault.open_pulled_object(&sealed, id, version);
            log.line(format!("{id} served at {version}: {served:?}"));
            assert!(served.is_err(), "{id} installed from a relay at {version}");
        }
    }
    assert_eq!(
        vault.open_session_credential("before").expect("open"),
        token("session-1")
    );
    assert_eq!(
        vault.open_payment_method("card").expect("open"),
        token("card-1")
    );
}

/// A copy opens only under the labels it was bound to: relabelled with
/// another version, moved to another object id, or a tombstone replayed at a
/// later version, it does not open, and an `id` field that names another
/// object than the one asked for is refused before any decryption.
#[test]
fn a_copy_opens_only_under_the_labels_it_was_bound_to() {
    let log = TestLog::new("a_copy_opens_only_under_the_labels_it_was_bound_to");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut vault = migrated_vault(&dir, &log);
    let bound = file(&vault, &work());
    assert_eq!(bound.bound_version, Some(5));

    assert_eq!(
        vault.open_bound_object(&bound, &work(), 5).expect("its own labels"),
        token("work-1")
    );
    let relabelled = vault.open_bound_object(&bound, &work(), 6);
    log.line(format!("relabelled: {relabelled:?}"));
    assert!(is_decryption_failure(&relabelled), "{relabelled:?}");

    let mut moved = bound.clone();
    moved.id = home();
    let moved_open = vault.open_bound_object(&moved, &home(), 5);
    log.line(format!("moved: {moved_open:?}"));
    assert!(is_decryption_failure(&moved_open), "{moved_open:?}");

    let wrong_field = vault.open_bound_object(&bound, &home(), 5);
    assert!(
        matches!(wrong_field, Err(VaultError::ObjectBinding(_))),
        "{wrong_field:?}"
    );
    let zero = vault.open_bound_object(&bound, &work(), 0);
    assert!(
        matches!(zero, Err(VaultError::ObjectBinding(_))),
        "{zero:?}"
    );

    // A tombstone opens as one at its version, and nowhere later.
    let tombstone = serde_json::json!({ "tombstone": true }).to_string().into_bytes();
    vault.seal_personal_with_id(&work(), &tombstone).expect("seal a tombstone");
    let deleted = file(&vault, &work());
    let at = deleted.bound_version.expect("bound");
    assert_eq!(
        vault.open_bound_object(&deleted, &work(), at).expect("the tombstone"),
        tombstone
    );
    let replayed = vault.open_bound_object(&deleted, &work(), at + 3);
    log.line(format!("replayed tombstone: {replayed:?}"));
    assert!(is_decryption_failure(&replayed), "{replayed:?}");
}

/// On a migrated vault a format-1 copy binds nothing and is refused as a
/// downgrade, whether a relay serves it or it is put back at rest.
#[test]
fn a_migrated_vault_refuses_format_1_as_a_downgrade() {
    let log = TestLog::new("a_migrated_vault_refuses_format_1_as_a_downgrade");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut vault = vault_in(&dir);
    vault.seal_personal_with_id(&work(), &token("work-1")).expect("seal");
    let format_1 = file(&vault, &work());
    vault.migrate_to_format_2().expect("the migration step");

    let pulled = vault.open_bound_object(&format_1, &work(), 7);
    log.line(format!("pulled format 1: {pulled:?}"));
    assert!(
        matches!(pulled, Err(VaultError::FormatDowngrade(_))),
        "{pulled:?}"
    );

    std::fs::write(
        vault.paths().object_file(&work()),
        serde_json::to_vec(&format_1).expect("json"),
    )
    .expect("put the format-1 file back");
    let at_rest = vault.open_object(&work());
    log.line(format!("format 1 at rest: {at_rest:?}"));
    assert!(
        matches!(at_rest, Err(VaultError::FormatDowngrade(_))),
        "{at_rest:?}"
    );
    assert!(matches!(
        vault.personal_copy_for_push(&work(), 3),
        Err(VaultError::FormatDowngrade(_))
    ));
}

/// A format-2 file at rest bound below the version the ledger acknowledged
/// is an older copy (restored from a backup, or written back by another
/// process), and is refused.
#[test]
fn an_older_format_2_file_at_rest_is_refused() {
    let log = TestLog::new("an_older_format_2_file_at_rest_is_refused");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut vault = migrated_vault(&dir, &log);
    let older = file(&vault, &work());
    assert!(vault.record_pushed_object(&older, 5).expect("acknowledged at 5"));
    vault.seal_personal_with_id(&work(), &token("work-2")).expect("seal again");
    let newer = vault.personal_copy_for_push(&work(), 6).expect("copy").expect("held");
    assert!(vault.record_pushed_object(&newer, 6).expect("acknowledged at 6"));
    assert_eq!(ledger(&vault, &work()), (6, Some(6)));

    std::fs::write(
        vault.paths().object_file(&work()),
        serde_json::to_vec(&older).expect("json"),
    )
    .expect("put the older file back");
    let opened = vault.open_object(&work());
    log.line(format!("older file: {opened:?}"));
    assert!(
        matches!(
            opened,
            Err(VaultError::StaleObject {
                version: 5,
                acknowledged: 6,
                ..
            })
        ),
        "{opened:?}"
    );
}

/// A push re-binds the DEK wrap of a copy to the version it presents and
/// leaves the payload as it is; the re-bound file is written only once the
/// relay acknowledged it, and not over a local write made meanwhile.
#[test]
fn a_push_rebinds_the_wrap_and_keeps_the_payload() {
    let log = TestLog::new("a_push_rebinds_the_wrap_and_keeps_the_payload");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut vault = migrated_vault(&dir, &log);
    let at_rest = file(&vault, &work());

    let same = vault.personal_copy_for_push(&work(), 5).expect("copy").expect("held");
    assert_eq!(same.wrapped_dek, at_rest.wrapped_dek, "already bound at 5");

    let rebound = vault.personal_copy_for_push(&work(), 9).expect("copy").expect("held");
    log.line(format!("re-bound to {:?}", rebound.bound_version));
    assert_eq!(rebound.bound_version, Some(9));
    assert_eq!(
        rebound.sealed_secret, at_rest.sealed_secret,
        "the payload stays"
    );
    assert_ne!(rebound.wrapped_dek, at_rest.wrapped_dek);
    assert_eq!(
        vault.open_bound_object(&rebound, &work(), 9).expect("open at 9"),
        token("work-1")
    );
    assert!(is_decryption_failure(&vault.open_bound_object(
        &rebound,
        &work(),
        5
    )));
    assert_eq!(
        file(&vault, &work()).bound_version,
        Some(5),
        "not written yet"
    );

    assert!(vault.record_pushed_object(&rebound, 9).expect("record"));
    assert_eq!(file(&vault, &work()).bound_version, Some(9));
    assert_eq!(ledger(&vault, &work()), (9, Some(9)));
    assert_eq!(vault.open_object(&work()).expect("open"), token("work-1"));

    // A local write lands between the push's read and its acknowledgement:
    // the newer write stays, and the next pass pushes it.
    let pushed = vault.personal_copy_for_push(&work(), 10).expect("copy").expect("held");
    vault.seal_personal_with_id(&work(), &token("work-2")).expect("a local write");
    assert!(!vault.record_pushed_object(&pushed, 10).expect("record"));
    assert_eq!(vault.open_object(&work()).expect("open"), token("work-2"));
    assert_eq!(ledger(&vault, &work()), (10, Some(9)));
}

/// A re-bind needs the vault's key: a locked vault pushes a copy already
/// bound at the version presented, and refuses to re-bind one.
#[test]
fn a_locked_vault_pushes_only_copies_already_bound() {
    let log = TestLog::new("a_locked_vault_pushes_only_copies_already_bound");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut vault = migrated_vault(&dir, &log);
    vault.lock();
    let bound = vault.personal_copy_for_push(&work(), 5);
    assert!(matches!(bound, Ok(Some(_))), "{bound:?}");
    let rebind = vault.personal_copy_for_push(&work(), 6);
    log.line(format!("locked re-bind: {rebind:?}"));
    assert!(matches!(rebind, Err(VaultError::Locked)), "{rebind:?}");
}

/// Only a device that holds nothing of a vault it has not migrated takes
/// the vault's format from a relay; it then writes format 2. A device that
/// holds an object runs the step instead.
#[test]
fn only_a_device_holding_nothing_takes_the_relays_format() {
    let log = TestLog::new("only_a_device_holding_nothing_takes_the_relays_format");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut fresh = vault_in(&dir);
    assert!(fresh.holds_no_object().expect("holds"));
    fresh.take_relay_format_2().expect("a new device takes format 2");
    assert_eq!(
        fresh.object_format_verdict().expect("verdict"),
        MarkerVerdict::Migrated
    );
    fresh.seal_personal_with_id(&work(), &token("work-1")).expect("seal");
    assert_eq!(file(&fresh, &work()).bound_version, Some(1));
    assert!(fresh.take_relay_format_2().is_err(), "already migrated");

    let other = tempfile::tempdir().expect("tempdir");
    let mut holding = vault_in(&other);
    holding.seal_personal_with_id(&work(), &token("work-1")).expect("seal");
    let refused = holding.take_relay_format_2();
    log.line(format!("a device with an object: {refused:?}"));
    assert!(refused.is_err());
    assert_eq!(
        holding.object_format_verdict().expect("verdict"),
        MarkerVerdict::NotMigrated
    );
}

/// A UMK rotation (a device revoked) re-binds each format-2 object under the
/// new UMK at the version its ledger entry moves to, and re-seals the
/// marker: the vault stays migrated and every object opens.
#[test]
fn a_umk_rotation_keeps_format_2_objects_and_the_marker() {
    let log = TestLog::new("a_umk_rotation_keeps_format_2_objects_and_the_marker");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut vault = Vault::open(dir.path().join("credentials"));
    vault.create_first_device(PASSPHRASE, "laptop").expect("first device");
    vault.seal_personal_with_id(&work(), &token("work-1")).expect("seal");
    vault.migrate_to_format_2().expect("the migration step");
    let before = ledger(&vault, &work());
    log.line(format!("before rotation: {before:?}"));

    let second = generate_device();
    let request = new_enrollment_request(&second, "workstation");
    let fingerprint = request.computed_fingerprint();
    vault.approve_enrollment(&request, &fingerprint).expect("enroll");
    vault.revoke_device(&second.id).expect("revoke: rotates the UMK");

    let after = ledger(&vault, &work());
    log.line(format!("after rotation: {after:?}"));
    assert_eq!(after.0, before.0 + 1);
    assert_eq!(file(&vault, &work()).bound_version, Some(after.0));
    assert_eq!(vault.open_object(&work()).expect("open"), token("work-1"));
    assert_eq!(
        vault.object_format_verdict().expect("verdict"),
        MarkerVerdict::Migrated
    );
}
