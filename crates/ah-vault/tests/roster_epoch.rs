// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A revocation's UMK rotation reaching the other devices through the signed
//! roster, synced through the relay: a device that has seen the rotated
//! roster refuses to seal under the old UMK, adopts the new UMK from its own
//! entry, and acknowledges it; the revoked device can do none of that; and
//! the relay cannot feed a device an older or altered roster, or count a
//! device as moved on that has not.
//!
//! The relay is a JSON round trip of the roster the revoking device holds,
//! as a sync pass would carry it.

use ah_vault::{
    DeviceRoster, EnrollmentGrant, GeneratedDevice, PassphraseBackend, RosterObservation, Vault,
    VaultError, generate_device, new_enrollment_request,
};
use ah_vault_crypto::wrap::unwrap_with_recipient;

const PASS_A: &str = "first-device-passphrase";
const PASS_B: &str = "second-device-own-passphrase";
const PASS_C: &str = "third-device-own-passphrase";
const SECRET: &[u8] = br#"{"token":"invented-roster-epoch-secret"}"#;

/// A per-test log file (AGENTS.md: each test writes its own; it is removed
/// when the test passes and its path and size are in every failure message).
struct TestLog(std::path::PathBuf);

impl TestLog {
    fn new(name: &str) -> Self {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let path = std::env::temp_dir().join(format!(
            "ah-vault-roster-epoch-{name}-{}-{nonce}.log",
            std::process::id()
        ));
        std::fs::write(&path, format!("{name}\n")).unwrap();
        Self(path)
    }

    fn record(&self, line: impl AsRef<str>) {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new().append(true).open(&self.0).unwrap();
        writeln!(file, "{}", line.as_ref()).unwrap();
    }

    fn context(&self) -> String {
        let size = std::fs::metadata(&self.0).map(|m| m.len()).unwrap_or(0);
        format!("log: {} ({size} bytes)", self.0.display())
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

fn grant_from(approver: &mut Vault, name: &str) -> (GeneratedDevice, EnrollmentGrant) {
    let generated = generate_device();
    let request = new_enrollment_request(&generated, name);
    let grant = approver
        .approve_enrollment_grant(&request, &request.computed_fingerprint())
        .unwrap();
    let grant = serde_json::from_slice(&serde_json::to_vec(&grant).unwrap()).unwrap();
    (generated, grant)
}

fn joined(approver: &mut Vault, name: &str, passphrase: &str) -> (tempfile::TempDir, Vault) {
    let (generated, grant) = grant_from(approver, name);
    let dir = tempfile::tempdir().unwrap();
    let mut vault = Vault::open(dir.path().join("credentials"));
    vault.join_with_grant(generated, &grant, passphrase).unwrap();
    (dir, vault)
}

/// `vault`'s roster as the relay carries it.
fn synced(vault: &Vault) -> DeviceRoster {
    serde_json::from_slice(&serde_json::to_vec(&vault.read_devices().unwrap()).unwrap()).unwrap()
}

/// Three devices, A (first), B and C (both approved by A), and C revoked by
/// A. Returns the vaults, the id of an object B sealed before the revoke,
/// the id of one A sealed after it, and A's roster from before the revoke.
struct Fleet {
    _dirs: Vec<tempfile::TempDir>,
    a: Vault,
    b: Vault,
    c: Vault,
    sealed_by_b_before: String,
    sealed_by_a_after: String,
    before_revoke: DeviceRoster,
}

fn fleet_with_c_revoked() -> Fleet {
    let dir_a = tempfile::tempdir().unwrap();
    let mut a = Vault::open(dir_a.path().join("credentials"));
    a.create_first_device(PASS_A, "device-a").unwrap();
    let (dir_b, mut b) = joined(&mut a, "device-b", PASS_B);
    let (dir_c, c) = joined(&mut a, "device-c", PASS_C);
    let sealed_by_b_before = b.seal_registry_credential("work", "codex", SECRET).unwrap();
    let before_revoke = synced(&a);
    let c_id = c.read_this_device().unwrap().id;
    a.revoke_device_reporting(&c_id, PASS_A).unwrap();
    let sealed_by_a_after = a.seal_registry_credential("work", "claude", SECRET).unwrap();
    Fleet {
        _dirs: vec![dir_a, dir_b, dir_c],
        a,
        b,
        c,
        sealed_by_b_before,
        sealed_by_a_after,
        before_revoke,
    }
}

/// B sees A's rotated roster: it stops sealing under the old UMK, adopts the
/// new one from its own entry (opening what A sealed after the revoke and
/// what it sealed itself before), seals again, and its acknowledgement takes
/// it off the list the rotation is pending on.
#[test]
fn a_roster_rotation_reaches_another_device_through_the_synced_roster() {
    let log = TestLog::new("rotation-reaches-b");
    let Fleet {
        _dirs,
        a,
        mut b,
        sealed_by_b_before,
        sealed_by_a_after,
        ..
    } = fleet_with_c_revoked();
    let rotated = synced(&a);
    let b_id = b.read_this_device().unwrap().id;
    let a_id = a.read_this_device().unwrap().id;
    let held_epoch = b.read_devices().unwrap().umk_epoch;
    assert_eq!(rotated.umk_epoch, held_epoch + 1, "{}", log.context());

    let pending = a.device_rotation_status(&[]).unwrap();
    log.record(format!("status before any acknowledgement: {pending:?}"));
    assert_eq!(pending.pending, vec![b_id.clone()], "{}", log.context());
    assert_eq!(
        pending.acknowledged,
        vec![a_id.clone()],
        "{}",
        log.context()
    );

    let observed = b.observe_device_roster(&rotated).unwrap();
    log.record(format!("B observes: {observed:?}"));
    assert_eq!(
        observed,
        RosterObservation::Newer {
            roster_version: rotated.roster_version,
            umk_epoch: rotated.umk_epoch,
            umk_rotated: true,
            lists_this_device: true,
        },
        "{}",
        log.context()
    );

    let refused = b.seal_registry_credential("work", "gemini", SECRET);
    log.record(format!("B seals under the old UMK: {refused:?}"));
    assert!(
        matches!(refused, Err(VaultError::StaleUmkEpoch { held, seen })
            if held == held_epoch && seen == rotated.umk_epoch),
        "a device that has seen a later UMK epoch must not seal under the old UMK; {}",
        log.context()
    );

    let projection = b.seal_projection(&a_id, "launch-before-adoption", SECRET);
    log.record(format!(
        "B seals a projection under the old UMK: {:?}",
        projection.as_ref().map(Vec::len)
    ));
    assert!(
        matches!(projection, Err(VaultError::StaleUmkEpoch { .. })),
        "a projection is sealed under the UMK too and must be refused as well; {}",
        log.context()
    );

    let adoption = b.adopt_device_roster(PASS_B).unwrap();
    log.record(format!("B adopts: {adoption:?}"));
    assert!(adoption.umk_rotated, "{}", log.context());
    assert_eq!(adoption.umk_epoch, rotated.umk_epoch, "{}", log.context());
    assert!(adoption.rewrapped_objects >= 1, "{}", log.context());

    let from_a = a.read_sealed_object(&sealed_by_a_after).unwrap().unwrap();
    assert_eq!(
        b.open_sealed_object(&from_a).unwrap(),
        SECRET,
        "B must open what A sealed after the revoke; {}",
        log.context()
    );
    assert_eq!(
        b.open_object(&sealed_by_b_before).unwrap(),
        SECRET,
        "B must still open what it sealed before the rotation; {}",
        log.context()
    );
    b.seal_registry_credential("work", "gemini", SECRET).unwrap();
    b.seal_projection(&a_id, "launch-after-adoption", SECRET).unwrap();

    // A fresh unlock reads the re-wrapped passphrase path.
    let b_dir = b.paths().vault_dir();
    drop(b);
    let mut reopened = Vault::open(b_dir.parent().unwrap());
    reopened.unlock(PASS_B).unwrap();
    assert_eq!(reopened.open_object(&sealed_by_b_before).unwrap(), SECRET);

    let ack = reopened.acknowledge_device_roster(PASS_B).unwrap();
    let status = a.device_rotation_status(std::slice::from_ref(&ack)).unwrap();
    log.record(format!("status with B's acknowledgement: {status:?}"));
    assert!(status.pending.is_empty(), "{}", log.context());

    // An acknowledgement the relay altered (here: claiming a later epoch)
    // is no longer B's signature and counts for nothing.
    let mut forged = ack;
    forged.umk_epoch += 1;
    let status = a.device_rotation_status(&[forged]).unwrap();
    assert_eq!(status.pending, vec![b_id], "{}", log.context());
}

/// C, the revoked device, sees the rotated roster: it is told it was
/// revoked, cannot adopt the new UMK or seal under the old one, opens
/// nothing A sealed after the revoke, and its device key unwraps no entry of
/// the rotated roster.
#[test]
fn a_revoked_device_cannot_adopt_the_rotated_roster() {
    let log = TestLog::new("revoked-c");
    let Fleet {
        _dirs,
        a,
        mut c,
        sealed_by_a_after,
        ..
    } = fleet_with_c_revoked();
    let rotated = synced(&a);

    let observed = c.observe_device_roster(&rotated).unwrap();
    log.record(format!("C observes: {observed:?}"));
    assert!(
        matches!(
            observed,
            RosterObservation::Newer {
                umk_rotated: true,
                lists_this_device: false,
                ..
            }
        ),
        "{}",
        log.context()
    );
    let adoption = c.adopt_device_roster(PASS_C);
    log.record(format!("C adopts: {adoption:?}"));
    assert!(
        matches!(adoption, Err(VaultError::DeviceRevoked)),
        "{}",
        log.context()
    );
    assert!(
        matches!(
            c.seal_registry_credential("work", "gemini", SECRET),
            Err(VaultError::StaleUmkEpoch { .. })
        ),
        "{}",
        log.context()
    );

    let from_a = a.read_sealed_object(&sealed_by_a_after).unwrap().unwrap();
    assert!(
        c.open_sealed_object(&from_a).is_err(),
        "the revoked device must not open what is sealed after the revoke; {}",
        log.context()
    );
    let wrapped = c.read_wrapped().unwrap();
    let ruk = PassphraseBackend::from_wrapped(&wrapped, PASS_C).root_unlock_key().unwrap();
    let c_keys = c.read_this_device().unwrap().unlock(&ruk).unwrap();
    for entry in &rotated.devices {
        assert!(
            unwrap_with_recipient(&c_keys.x25519, &entry.wrapped_umk).is_err(),
            "the revoked device key must unwrap no entry of the rotated roster; {}",
            log.context()
        );
    }
}

/// The relay cannot feed B an older roster than the one B has seen, nor an
/// altered one, nor an acknowledgement that takes the rotation off a device
/// that has not adopted it.
#[test]
fn a_relay_cannot_feed_a_device_an_older_or_altered_roster() {
    let log = TestLog::new("relay-older-altered");
    let Fleet {
        _dirs,
        a,
        mut b,
        before_revoke,
        ..
    } = fleet_with_c_revoked();
    let rotated = synced(&a);
    b.observe_device_roster(&rotated).unwrap();

    // A's roster from before the revoke (later than B's own, older than the
    // rotated one B has seen) still lists the revoked device.
    let older = b.observe_device_roster(&before_revoke);
    log.record(format!("B is offered the pre-revoke roster: {older:?}"));
    assert!(
        matches!(older, Err(VaultError::RosterRollback { .. })),
        "a roster older than the newest seen must be refused; {}",
        log.context()
    );

    let mut altered = rotated.clone();
    altered.umk_epoch += 1;
    let refused = b.observe_device_roster(&altered);
    log.record(format!("B is offered an altered roster: {refused:?}"));
    assert!(
        matches!(refused, Err(VaultError::RosterRefused(_))),
        "a roster changed after it was signed must be refused; {}",
        log.context()
    );

    // Nor one presented as a later rotation the vault never signed: it
    // would stop this device sealing until adopted, and adoption would
    // unwrap from it.
    let mut forged_later = rotated.clone();
    forged_later.roster_version += 1;
    forged_later.umk_epoch += 1;
    let refused = b.observe_device_roster(&forged_later);
    log.record(format!(
        "B is offered a later roster the vault did not sign: {refused:?}"
    ));
    assert!(
        matches!(refused, Err(VaultError::RosterRefused(_))),
        "a later roster the vault did not sign must be refused; {}",
        log.context()
    );

    // The adoption still takes the roster B saw first.
    let adoption = b.adopt_device_roster(PASS_B).unwrap();
    assert_eq!(
        adoption.roster_version,
        rotated.roster_version,
        "{}",
        log.context()
    );
    assert_eq!(adoption.umk_epoch, rotated.umk_epoch, "{}", log.context());
}

/// A device that missed a revocation goes on changing its roster at the old
/// UMK epoch until its version passes the revoking device's. That roster
/// still wraps the old UMK to every device and lists the revoked one; the
/// revoking device must refuse it rather than adopt it and undo the
/// revocation.
#[test]
fn a_roster_from_a_device_that_missed_the_revocation_cannot_undo_it() {
    let log = TestLog::new("stale-branch");
    let Fleet {
        _dirs,
        mut a,
        mut b,
        ..
    } = fleet_with_c_revoked();
    let held = a.read_devices().unwrap();
    let b_id = b.read_this_device().unwrap().id;
    let mut renames = 0;
    while b.read_devices().unwrap().roster_version <= held.roster_version {
        renames += 1;
        b.rename_device(&b_id, &format!("device-b-{renames}")).unwrap();
    }
    let stale = synced(&b);
    log.record(format!(
        "A holds v{} epoch {}; B offers v{} epoch {} after {renames} renames",
        held.roster_version, held.umk_epoch, stale.roster_version, stale.umk_epoch
    ));
    assert!(stale.umk_epoch < held.umk_epoch, "{}", log.context());

    let refused = a.observe_device_roster(&stale);
    log.record(format!("A observes B's stale roster: {refused:?}"));
    assert!(
        matches!(refused, Err(VaultError::RosterRefused(_))),
        "a roster at an older UMK epoch must be refused; {}",
        log.context()
    );
    let adoption = a.adopt_device_roster(PASS_A).unwrap();
    assert_eq!(adoption.umk_epoch, held.umk_epoch, "{}", log.context());
    assert_eq!(
        a.read_devices().unwrap().roster_version,
        held.roster_version,
        "{}",
        log.context()
    );
}
