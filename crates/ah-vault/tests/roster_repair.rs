// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Repairing a device roster poisoned before every entry had to verify, and
//! the roster API around it: the audit that finds such an entry, the approval
//! that refuses to ship it, the revocation that reports dropping it, and the
//! repair that signs what the operator vouches for, drops the rest and
//! rotates the UMK away from it.
//!
//! The poisoned state is written into `devices.json` directly, exactly as a
//! join through a malicious relay followed by a revocation left it before
//! the fix: an entry with the relay's X25519 key, holding the UMK wrapped to
//! that key.

use ah_vault::{
    DeviceRecord, EnrollmentGrant, EntryStatus, Fingerprint, GeneratedDevice, PassphraseBackend,
    RosterSignatureStatus, Vault, VaultError, generate_device, new_enrollment_request,
};
use ah_vault_crypto::SymmetricKey;
use ah_vault_crypto::wrap::{RecipientPublicKey, unwrap_with_recipient, wrap_to_recipient};

const PASS_A: &str = "first-device-passphrase";
const PASS_B: &str = "second-device-own-passphrase";
const PASS_C: &str = "third-device-own-passphrase";
const SECRET: &[u8] = br#"{"token":"invented-roster-repair-secret"}"#;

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
            "ah-vault-roster-repair-{name}-{}-{nonce}.log",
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

fn first_device() -> (tempfile::TempDir, Vault) {
    let dir = tempfile::tempdir().unwrap();
    let mut vault = Vault::open(dir.path().join("credentials"));
    vault.create_first_device(PASS_A, "device-a").unwrap();
    (dir, vault)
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

/// The UMK `vault` (a device, unlocked under `passphrase`) holds, read the way
/// another device would: its own roster entry, unwrapped with its device key.
fn current_umk(vault: &Vault, passphrase: &str) -> SymmetricKey {
    let wrapped = vault.read_wrapped().unwrap();
    let ruk = PassphraseBackend::from_wrapped(&wrapped, passphrase).root_unlock_key().unwrap();
    let this = vault.read_this_device().unwrap();
    let keys = this.unlock(&ruk).unwrap();
    let entry = vault.read_devices().unwrap().get(&this.id).unwrap().clone();
    unwrap_with_recipient(&keys.x25519, &entry.wrapped_umk).unwrap()
}

/// Rewrite `vault`'s stored roster with `change`, as an older build or a
/// relay-fed join left it (the whole-roster signature is not renewed).
fn rewrite_roster(vault: &Vault, change: impl FnOnce(&mut ah_vault::DeviceRoster)) {
    let mut roster = vault.read_devices().unwrap();
    change(&mut roster);
    std::fs::write(
        vault.paths().devices_file(),
        serde_json::to_vec_pretty(&roster).unwrap(),
    )
    .unwrap();
}

/// Plant `attacker`'s key in `vault`'s stored roster, holding `umk` wrapped
/// to it: what a join through a malicious relay followed by a revocation
/// left before revocations checked signatures. Returns the planted id.
fn plant_holding(vault: &Vault, attacker: &GeneratedDevice, umk: &SymmetricKey) -> String {
    let id = "a11ce000000000000000000000000000".to_string();
    let template = vault.read_devices().unwrap().devices[0].clone();
    let planted = DeviceRecord {
        id: id.clone(),
        name: "laptop".to_string(),
        x25519_public: attacker.x25519_public(),
        ed25519_public: attacker.ed25519_public(),
        wrapped_umk: wrap_to_recipient(
            &RecipientPublicKey::from_bytes(attacker.x25519_public()),
            umk,
        )
        .unwrap(),
        inviter_signature: Vec::new(),
        ..template
    };
    rewrite_roster(vault, |roster| roster.devices.push(planted));
    id
}

/// A roster poisoned before the fix: the audit names the planted entry, an
/// approval refuses to ship it (with the identity keys wrapped under the UMK
/// it holds), and the repair drops it and rotates the UMK, after which the
/// planted key opens nothing sealed and approvals work again.
#[test]
fn a_roster_repair_drops_a_planted_entry_and_rotates_the_umk() {
    let log = TestLog::new("repair-planted");
    let (_dir_a, mut a) = first_device();
    let (_dir_b, mut b) = joined(&mut a, "device-b", PASS_B);
    let b_id = b.read_this_device().unwrap().id;
    let stolen = current_umk(&b, PASS_B);
    let attacker = generate_device();
    let planted = plant_holding(&b, &attacker, &stolen);

    let audit = b.audit_device_roster().unwrap();
    log.record(format!("audit before: {audit:?}"));
    let unverified: Vec<_> = audit.unverified().map(|e| e.id.clone()).collect();
    assert_eq!(unverified, vec![planted.clone()], "{}", log.context());
    assert_eq!(
        audit.signature,
        RosterSignatureStatus::DoesNotVerify,
        "{}",
        log.context()
    );

    let before = std::fs::read(b.paths().devices_file()).unwrap();
    let request = new_enrollment_request(&generate_device(), "device-c");
    let refused = b.approve_enrollment_grant(&request, &request.computed_fingerprint());
    log.record(format!(
        "approve while poisoned: {:?}",
        refused.as_ref().err()
    ));
    assert!(
        matches!(&refused, Err(VaultError::UnverifiedDevices(ids)) if ids == &vec![planted.clone()]),
        "{}",
        log.context()
    );
    assert_eq!(
        std::fs::read(b.paths().devices_file()).unwrap(),
        before,
        "nothing written"
    );

    let repair = b.repair_device_roster(PASS_B, &[]).unwrap();
    log.record(format!("repair: {repair:?}"));
    assert!(repair.rotated, "{}", log.context());
    assert_eq!(
        repair.dropped.iter().map(|d| d.id.clone()).collect::<Vec<_>>(),
        vec![planted.clone()],
        "{}",
        log.context()
    );
    assert!(repair.signed.is_empty(), "{}", log.context());
    assert_eq!(repair.umk_epoch, 2, "{}", log.context());

    let roster = b.read_devices().unwrap();
    assert!(!roster.contains(&planted), "{}", log.context());
    let audit = b.audit_device_roster().unwrap();
    assert_eq!(audit.unverified().count(), 0, "{}", log.context());
    assert_eq!(
        audit.signature,
        RosterSignatureStatus::Valid,
        "{}",
        log.context()
    );

    let id = b.seal_registry_credential("work", "claude", SECRET).unwrap();
    let sealed = b.read_sealed_object(&id).unwrap().unwrap();
    assert!(
        sealed.open(&stolen).is_err(),
        "the stolen UMK opens nothing new; {}",
        log.context()
    );
    assert_eq!(sealed.open(&current_umk(&b, PASS_B)).unwrap(), SECRET);
    assert!(roster.contains(&b_id));

    // Approvals work again, and the new device joins.
    let (_dir_c, c) = joined(&mut b, "device-c", PASS_C);
    assert_eq!(
        c.read_devices().unwrap().devices.len(),
        3,
        "{}",
        log.context()
    );
}

/// A fleet enrolled before rosters were signed: the first device's entry
/// carries no signature. The first device's own next approval signs its
/// entry; another device repairs its roster by vouching for the first
/// device's fingerprint (no rotation: nothing is dropped); a vouch that names
/// no entry is refused and changes nothing.
#[test]
fn a_roster_repair_signs_a_legacy_first_device_the_operator_vouches_for() {
    let log = TestLog::new("repair-legacy");
    let (_dir_a, mut a) = first_device();
    let a_id = a.read_this_device().unwrap().id;
    let (_dir_b, mut b) = joined(&mut a, "device-b", PASS_B);
    let legacy = |roster: &mut ah_vault::DeviceRoster| {
        for device in roster.devices.iter_mut().filter(|d| d.self_enrolled) {
            device.inviter_signature.clear();
            device.self_enrolled = false;
        }
        roster.roster_version = 0;
        roster.signed_by.clear();
        roster.signature.clear();
    };
    rewrite_roster(&a, legacy);
    rewrite_roster(&b, legacy);

    // On B, A is a device nothing vouches for.
    let audit = b.audit_device_roster().unwrap();
    log.record(format!("B before: {audit:?}"));
    assert_eq!(audit.signature, RosterSignatureStatus::Missing);
    assert_eq!(
        audit.unverified().map(|e| e.id.clone()).collect::<Vec<_>>(),
        vec![a_id.clone()]
    );
    let request = new_enrollment_request(&generate_device(), "device-c");
    assert!(matches!(
        b.approve_enrollment_grant(&request, &request.computed_fingerprint()),
        Err(VaultError::UnverifiedDevices(_))
    ));

    // A vouch for a device that is not on the roster changes nothing.
    let before = std::fs::read(b.paths().devices_file()).unwrap();
    let stranger: Fingerprint = generate_device().fingerprint();
    assert!(matches!(
        b.repair_device_roster(PASS_B, &[stranger]),
        Err(VaultError::DeviceNotFound(_))
    ));
    assert_eq!(std::fs::read(b.paths().devices_file()).unwrap(), before);

    let umk_before = current_umk(&b, PASS_B);
    let a_fingerprint = b.read_devices().unwrap().get(&a_id).unwrap().fingerprint();
    let repair = b.repair_device_roster(PASS_B, &[a_fingerprint]).unwrap();
    log.record(format!("B repair: {repair:?}"));
    assert_eq!(repair.signed, vec![a_id.clone()], "{}", log.context());
    assert!(
        repair.dropped.is_empty() && !repair.rotated,
        "{}",
        log.context()
    );
    let audit = b.audit_device_roster().unwrap();
    assert_eq!(audit.unverified().count(), 0, "{}", log.context());
    assert_eq!(
        audit.signature,
        RosterSignatureStatus::Valid,
        "{}",
        log.context()
    );
    assert!(b.read_devices().unwrap().get(&a_id).unwrap().self_enrolled);
    assert_eq!(
        current_umk(&b, PASS_B).as_bytes(),
        umk_before.as_bytes(),
        "no rotation"
    );

    // On A, its own unsigned entry is the next approval's to sign.
    let audit = a.audit_device_roster().unwrap();
    assert_eq!(
        audit.entries.iter().find(|e| e.id == a_id).unwrap().status,
        EntryStatus::OwnEntryUnsigned,
        "{}",
        log.context()
    );
    let (_dir_c, c) = joined(&mut a, "device-c", PASS_C);
    assert_eq!(
        c.read_devices().unwrap().devices.len(),
        3,
        "{}",
        log.context()
    );
    assert_eq!(a.audit_device_roster().unwrap().unverified().count(), 0);
}

/// A revocation reports the unverified entries it dropped beside the revoked
/// device, and a revocation or a repair with a passphrase that is not this
/// vault's is refused before anything is written.
#[test]
fn a_roster_revocation_reports_what_it_dropped_and_checks_the_passphrase() {
    let log = TestLog::new("revocation-report");
    let (_dir_a, mut a) = first_device();
    let a_id = a.read_this_device().unwrap().id;
    let (_dir_b, mut b) = joined(&mut a, "device-b", PASS_B);
    let b_id = b.read_this_device().unwrap().id;
    let attacker = generate_device();
    let planted = plant_holding(&b, &attacker, &current_umk(&b, PASS_B));

    let roster_before = std::fs::read(b.paths().devices_file()).unwrap();
    let key_before = std::fs::read(b.paths().umk_file()).unwrap();
    let wrong = b.revoke_device_reporting(&a_id, "not-this-vaults-passphrase");
    log.record(format!("wrong passphrase: {:?}", wrong.as_ref().err()));
    assert!(
        matches!(wrong, Err(VaultError::Crypto(_))),
        "{}",
        log.context()
    );
    assert!(b.repair_device_roster("not-this-vaults-passphrase", &[]).is_err());
    assert_eq!(
        std::fs::read(b.paths().devices_file()).unwrap(),
        roster_before
    );
    assert_eq!(std::fs::read(b.paths().umk_file()).unwrap(), key_before);

    let revocation = b.revoke_device_reporting(&a_id, PASS_B).unwrap();
    log.record(format!("revocation: {revocation:?}"));
    assert_eq!(revocation.revoked, a_id, "{}", log.context());
    assert_eq!(revocation.remaining, vec![b_id], "{}", log.context());
    assert_eq!(
        revocation.dropped_unverified.iter().map(|d| d.id.clone()).collect::<Vec<_>>(),
        vec![planted],
        "{}",
        log.context()
    );
    assert_eq!(revocation.umk_epoch, 2, "{}", log.context());
}

/// A rename is signed at the next roster version when the vault is unlocked;
/// one made while locked leaves the roster signature stale until then.
#[test]
fn a_roster_rename_is_signed_when_the_vault_is_unlocked() {
    let (_dir_a, mut a) = first_device();
    let a_id = a.read_this_device().unwrap().id;
    let version = a.read_devices().unwrap().roster_version;

    a.lock();
    a.rename_device(&a_id, "renamed-while-locked").unwrap();
    let audit = a.audit_device_roster().unwrap();
    assert_eq!(audit.signature, RosterSignatureStatus::DoesNotVerify);
    assert_eq!(audit.roster_version, version);

    a.unlock(PASS_A).unwrap();
    a.rename_device(&a_id, "renamed-while-unlocked").unwrap();
    let audit = a.audit_device_roster().unwrap();
    assert_eq!(audit.signature, RosterSignatureStatus::Valid);
    assert_eq!(audit.roster_version, version + 1);
    assert_eq!(audit.entries[0].name, "renamed-while-unlocked");
}

/// A revocation whose roster cannot be signed (here its version counter is
/// at its limit) is refused before any object file changes: what was sealed
/// still opens, in the same session and after a fresh unlock from
/// `umk.json`. A refusal that came after the DEKs were re-wrapped would
/// leave them under a UMK that was never persisted.
#[test]
fn a_roster_revocation_that_cannot_sign_leaves_every_object_readable() {
    let log = TestLog::new("revocation-cannot-sign");
    let (dir_a, mut a) = first_device();
    let (_dir_b, b) = joined(&mut a, "device-b", PASS_B);
    let b_id = b.read_this_device().unwrap().id;
    let id = a.seal_registry_credential("work", "claude", SECRET).unwrap();
    rewrite_roster(&a, |roster| roster.roster_version = u64::MAX);

    let refused = a.revoke_device_reporting(&b_id, PASS_A);
    log.record(format!(
        "revoke with the roster version at its limit: {refused:?}"
    ));
    assert!(
        matches!(refused, Err(VaultError::Malformed(_))),
        "a roster that cannot advance must refuse the revoke; {}",
        log.context()
    );
    assert_eq!(
        a.open_object(&id).unwrap(),
        SECRET,
        "the session must still open what it sealed; {}",
        log.context()
    );

    let mut reopened = Vault::open(dir_a.path().join("credentials"));
    reopened.unlock(PASS_A).unwrap();
    let opened = reopened.open_object(&id);
    log.record(format!(
        "after a fresh unlock: {:?}",
        opened.as_ref().map(Vec::len)
    ));
    assert_eq!(
        opened.ok().as_deref(),
        Some(SECRET),
        "a fresh unlock must still open what was sealed; {}",
        log.context()
    );
    assert!(
        a.read_devices().unwrap().contains(&b_id),
        "the refused revoke must leave the roster as it was; {}",
        log.context()
    );
}
