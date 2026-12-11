// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A device that joins a vault from an enrollment grant takes the vault's
//! format from the approving device's format marker, sealed into the grant
//! (`specs/Platform-Login-and-Credential-Sync.md` § "Object binding", "A new
//! device's first pass"), not from what the relay serves its first pass.
//!
//! No mocks: real vault directories in temp dirs; the "relay" between the
//! devices is a JSON round trip of the grant, which is what the relay stores
//! and may alter.

use ah_vault::{
    ENROLLMENT_FORMAT_MARKER_REQUIRED, ENROLLMENT_GRANT_SIGHTING, EnrollmentGrant, ObjectFormat,
    Vault, VaultError, generate_device, new_enrollment_request,
};
use ah_vault_crypto::vault_format::MarkerVerdict;

const PASS_A: &str = "approving-device-passphrase";
const PASS_B: &str = "joining-device-passphrase";

/// Device A creates the vault and seals a credential, and migrates the vault
/// to format 2 when `migrated`.
fn approving_device(dir: &tempfile::TempDir, migrated: bool) -> Vault {
    let mut a = Vault::open(dir.path().join("credentials"));
    a.create_first_device(PASS_A, "device-a").expect("create the vault");
    a.seal_registry_credential("work", "claude", br#"{"token":"work-1"}"#)
        .expect("seal");
    if migrated {
        a.migrate_to_format_2().expect("the migration step");
    }
    a
}

/// A grant from `a` for a new device, as the relay hands it back (JSON), with
/// the device's keypair.
fn grant_for(a: &mut Vault, name: &str) -> (ah_vault::GeneratedDevice, EnrollmentGrant) {
    let generated = generate_device();
    let request = new_enrollment_request(&generated, name);
    let grant = a
        .approve_enrollment_grant(&request, &request.computed_fingerprint())
        .expect("approve");
    let grant: EnrollmentGrant =
        serde_json::from_slice(&serde_json::to_vec(&grant).expect("json")).expect("json");
    (generated, grant)
}

/// A grant for a migrated vault starts the joining device migrated: it
/// refuses format-1 copies from its first pass, whatever the relay serves.
#[test]
fn a_device_joining_a_migrated_vault_starts_migrated() {
    let (dir_a, dir_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut a = approving_device(&dir_a, true);
    let (generated, grant) = grant_for(&mut a, "device-b");
    assert!(
        grant.format_marker.is_some(),
        "the grant carries the marker"
    );

    let mut b = Vault::open(dir_b.path().join("credentials"));
    b.join_with_grant(generated, &grant, PASS_B).expect("join");
    assert_eq!(
        b.object_format_verdict().expect("verdict"),
        MarkerVerdict::Migrated
    );
}

/// A grant for a vault in format 1 leaves the joining device in format 1.
#[test]
fn a_device_joining_a_vault_in_format_1_starts_in_format_1() {
    let (dir_a, dir_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut a = approving_device(&dir_a, false);
    let (generated, grant) = grant_for(&mut a, "device-b");
    assert!(
        grant.format_marker.is_some(),
        "the grant carries the marker"
    );

    let mut b = Vault::open(dir_b.path().join("credentials"));
    b.join_with_grant(generated, &grant, PASS_B).expect("join");
    assert_eq!(
        b.object_format_verdict().expect("verdict"),
        MarkerVerdict::NotMigrated
    );
}

/// A relay that strips the marker from the grant of a migrated vault: while
/// the marker is required the joining device refuses the grant and writes
/// nothing; otherwise it would join in format 1.
#[test]
fn a_grant_without_its_format_marker_is_refused_while_required() {
    let (dir_a, dir_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut a = approving_device(&dir_a, true);
    let (generated, mut grant) = grant_for(&mut a, "device-b");
    grant.format_marker = None;

    let mut b = Vault::open(dir_b.path().join("credentials"));
    let joined = b.join_with_grant(generated, &grant, PASS_B);
    if ENROLLMENT_FORMAT_MARKER_REQUIRED {
        assert!(
            matches!(joined, Err(VaultError::Malformed(message)) if message.contains("format marker")),
            "{joined:?}"
        );
        assert!(!b.is_initialized(), "nothing is written");
    } else {
        joined.expect("join");
        assert_eq!(
            b.object_format_verdict().expect("verdict"),
            MarkerVerdict::NotMigrated
        );
    }
}

/// The marker is sealed for one joining device and one vault: a relay that
/// moves the marker of a grant for a vault in format 1 into another device's
/// grant of the same vault, once the vault is migrated, gets the grant
/// refused, and an altered marker is refused too.
#[test]
fn a_format_marker_moved_to_another_grant_or_altered_is_refused() {
    let (dir_a, dir_b, dir_c) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let mut a = approving_device(&dir_a, false);
    let (_, format_1_grant) = grant_for(&mut a, "device-c");
    a.migrate_to_format_2().expect("the migration step");
    let (generated, mut grant) = grant_for(&mut a, "device-b");
    grant.format_marker = format_1_grant.format_marker.clone();

    let mut b = Vault::open(dir_b.path().join("credentials"));
    let joined = b.join_with_grant(generated, &grant, PASS_B);
    assert!(
        matches!(joined, Err(VaultError::Malformed(message)) if message.contains("format marker")),
        "{joined:?}"
    );
    assert!(!b.is_initialized(), "nothing is written");

    let (generated, mut grant) = grant_for(&mut a, "device-c2");
    let mut marker = grant.format_marker.clone().expect("marker");
    let last = marker.pop().expect("a hex digit");
    marker.push(if last == '0' { '1' } else { '0' });
    grant.format_marker = Some(marker);
    let mut c = Vault::open(dir_c.path().join("credentials"));
    let joined = c.join_with_grant(generated, &grant, PASS_B);
    assert!(
        matches!(joined, Err(VaultError::Malformed(message)) if message.contains("format marker")),
        "{joined:?}"
    );
    assert!(!c.is_initialized(), "nothing is written");
}

/// An approving device that has not migrated the vault but has seen it
/// migrated elsewhere (a format-2 copy that opened under the vault's key,
/// which a relay cannot make) seals format 2: the joining device starts
/// migrated rather than in format 1.
#[test]
fn an_approver_that_saw_the_vault_migrated_elsewhere_grants_format_2() {
    let (dir_a, dir_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut a = approving_device(&dir_a, false);
    a.record_format_2_seen("acct_work_claude").expect("seen migrated elsewhere");
    assert_eq!(
        a.object_format_verdict().expect("verdict"),
        MarkerVerdict::NotMigrated
    );
    let (generated, grant) = grant_for(&mut a, "device-b");

    let mut b = Vault::open(dir_b.path().join("credentials"));
    b.join_with_grant(generated, &grant, PASS_B).expect("join");
    assert_eq!(
        b.object_format_verdict().expect("verdict"),
        MarkerVerdict::Migrated
    );
}

/// A host that enrolls again and keeps the objects it held, unmigrated
/// (`join_with_grant_moving_aside`), is not marked migrated by a grant for
/// a migrated vault: its own format-1 write stays readable, and it records
/// the vault as migrated elsewhere, so its sync pauses until its user runs
/// the step, which certifies that write and clears the sighting.
#[test]
fn a_host_enrolling_again_over_its_held_objects_pauses_for_the_step() {
    let (dir_a, dir_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut a = approving_device(&dir_a, false);
    let (generated, grant) = grant_for(&mut a, "device-b");
    let mut b = Vault::open(dir_b.path().join("credentials"));
    b.join_with_grant(generated, &grant, PASS_B).expect("join");
    b.unlock(PASS_B).expect("unlock");
    let own = b
        .seal_registry_credential("home", "claude", br#"{"token":"b-own"}"#)
        .expect("an own write");

    a.migrate_to_format_2().expect("the step on the approving device");
    let (generated, grant) = grant_for(&mut a, "device-b-again");
    let mut b = Vault::open(dir_b.path().join("credentials"));
    b.join_with_grant_moving_aside(generated, &grant, PASS_B).expect("enroll again");
    b.unlock(PASS_B).expect("unlock");
    assert_eq!(
        b.object_format_verdict().expect("verdict"),
        MarkerVerdict::NotMigrated
    );
    assert_eq!(
        b.format_2_seen().expect("sighting").as_deref(),
        Some(ENROLLMENT_GRANT_SIGHTING)
    );
    assert_eq!(
        b.open_object(&own).expect("the own write stays readable"),
        br#"{"token":"b-own"}"#
    );

    let step = b.migrate_to_format_2().expect("the step");
    assert!(step.resealed.contains(&own), "{step:?}");
    assert_eq!(
        b.object_format_verdict().expect("verdict"),
        MarkerVerdict::Migrated
    );
    assert_eq!(b.format_2_seen().expect("sighting"), None);
}

/// **A held copy without its ledger certifies nothing.** The host enrolls
/// again over a vault copied without its sync state: nothing tells its own
/// writes from what a relay fed the copy's source, so every held object is
/// recorded as relay content and the step leaves it for the relay's format-2
/// copies, in format 1 at rest.
#[test]
fn a_held_copy_without_its_ledger_certifies_nothing() {
    let (dir_a, dir_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut a = approving_device(&dir_a, false);
    let (generated, grant) = grant_for(&mut a, "device-b");
    let mut b = Vault::open(dir_b.path().join("credentials"));
    b.join_with_grant(generated, &grant, PASS_B).expect("join");
    b.unlock(PASS_B).expect("unlock");
    let held = b
        .seal_registry_credential("home", "claude", br#"{"token":"held"}"#)
        .expect("a held object");
    let ledger = dir_b.path().join("credentials").join("vault").join("sync-state.toml");
    std::fs::remove_file(&ledger).expect("the copy comes without its ledger");

    a.migrate_to_format_2().expect("the step on the approving device");
    let (generated, grant) = grant_for(&mut a, "device-b-again");
    let mut b = Vault::open(dir_b.path().join("credentials"));
    b.join_with_grant_moving_aside(generated, &grant, PASS_B).expect("enroll again");
    b.unlock(PASS_B).expect("unlock");
    assert_eq!(
        b.format_2_seen().expect("sighting").as_deref(),
        Some(ENROLLMENT_GRANT_SIGHTING)
    );
    assert!(b.relay_content().expect("record").contains(&held));

    let step = b.migrate_to_format_2().expect("the step");
    assert_eq!(step.left_for_relay, vec![held.clone()], "{step:?}");
    assert!(!step.resealed.contains(&held), "{step:?}");
    let at_rest = b.read_sealed_object(&held).expect("read").expect("held");
    assert_eq!(at_rest.format(), ObjectFormat::Format1, "not certified");
}

/// **A stale sighting does not outlive a migrated join.** A new host that
/// holds nothing of the vault but a sighting left from before, and a host
/// already migrated that holds one, forget it as they join a migrated vault:
/// it would otherwise pause every pass, and the step that clears it does not
/// run on a migrated vault.
#[test]
fn a_stale_sighting_is_forgotten_by_a_migrated_join() {
    let (dir_a, dir_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut a = approving_device(&dir_a, true);
    let vault_dir = dir_b.path().join("credentials").join("vault");
    std::fs::create_dir_all(&vault_dir).expect("vault dir");
    std::fs::write(vault_dir.join("format-2-seen.json"), b"stale").expect("a stale sighting");
    let mut b = Vault::open(dir_b.path().join("credentials"));
    assert!(b.format_2_seen().expect("sighting").is_some());
    let (generated, grant) = grant_for(&mut a, "device-b");
    b.join_with_grant(generated, &grant, PASS_B).expect("join");
    b.unlock(PASS_B).expect("unlock");
    assert_eq!(
        b.object_format_verdict().expect("verdict"),
        MarkerVerdict::Migrated
    );
    assert_eq!(b.format_2_seen().expect("sighting"), None, "a new host");

    b.seal_registry_credential("home", "claude", br#"{"token":"b-own"}"#)
        .expect("an own write");
    b.record_format_2_seen("stale").expect("a stale sighting");
    let (generated, grant) = grant_for(&mut a, "device-b-again");
    let mut b = Vault::open(dir_b.path().join("credentials"));
    b.join_with_grant_moving_aside(generated, &grant, PASS_B).expect("enroll again");
    b.unlock(PASS_B).expect("unlock");
    assert_eq!(
        b.object_format_verdict().expect("verdict"),
        MarkerVerdict::Migrated
    );
    assert_eq!(
        b.format_2_seen().expect("sighting"),
        None,
        "a migrated host"
    );
}
