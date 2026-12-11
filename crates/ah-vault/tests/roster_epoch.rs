// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A revocation's UMK rotation and what guards it until the roster sync
//! lands: a device that has recorded a later UMK epoch refuses to seal under
//! the old UMK; a host holding the rotated roster refuses a roster from a
//! device that missed the revocation, however far that device's own
//! version has advanced; and the revoked device's key opens nothing sealed
//! after the revocation.
//!
//! The roster sync itself (observing and adopting a synced roster,
//! acknowledgements) is not built yet: it waits until rosters are chained
//! and the signing key rotates at revocation, because a revoked device still
//! holds the identity key and could sign a later roster.

use ah_vault::{
    DeviceRoster, EnrollmentGrant, GeneratedDevice, PassphraseBackend, Vault, VaultError,
    generate_device, new_enrollment_request,
};
use ah_vault_crypto::wrap::unwrap_with_recipient;

const PASS_A: &str = "first-device-passphrase";
const PASS_B: &str = "second-device-own-passphrase";
const PASS_C: &str = "third-device-own-passphrase";
const PASS_H: &str = "joining-host-passphrase";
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

/// `vault`'s roster as the relay carries it (a JSON round trip).
fn synced(vault: &Vault) -> DeviceRoster {
    serde_json::from_slice(&serde_json::to_vec(&vault.read_devices().unwrap()).unwrap()).unwrap()
}

/// Three devices, A (first), B and C (both approved by A), and C revoked by
/// A. Returns the vaults and the id of an object A sealed after the revoke.
struct Fleet {
    _dirs: Vec<tempfile::TempDir>,
    a: Vault,
    b: Vault,
    c: Vault,
    sealed_by_a_after: String,
}

fn fleet_with_c_revoked() -> Fleet {
    let dir_a = tempfile::tempdir().unwrap();
    let mut a = Vault::open(dir_a.path().join("credentials"));
    a.create_first_device(PASS_A, "device-a").unwrap();
    let (dir_b, b) = joined(&mut a, "device-b", PASS_B);
    let (dir_c, c) = joined(&mut a, "device-c", PASS_C);
    let c_id = c.read_this_device().unwrap().id;
    a.revoke_device_reporting(&c_id, PASS_A).unwrap();
    let sealed_by_a_after = a.seal_registry_credential("work", "claude", SECRET).unwrap();
    Fleet {
        _dirs: vec![dir_a, dir_b, dir_c],
        a,
        b,
        c,
        sealed_by_a_after,
    }
}

/// B has recorded A's rotated roster (as the roster sync will once it has
/// verified it): every seal under the UMK B holds is refused, a projection's
/// inner layer included, because the revoked device can open that UMK. A
/// recorded roster at the epoch B holds stops nothing.
#[test]
fn a_seal_under_an_older_umk_epoch_is_refused_once_a_later_roster_is_recorded() {
    let log = TestLog::new("seal-guard");
    let Fleet {
        _dirs, a, mut b, ..
    } = fleet_with_c_revoked();
    let rotated = synced(&a);
    let a_id = a.read_this_device().unwrap().id;
    let held_epoch = b.read_devices().unwrap().umk_epoch;
    assert_eq!(rotated.umk_epoch, held_epoch + 1, "{}", log.context());
    b.seal_registry_credential("work", "gemini", SECRET).unwrap();

    std::fs::write(
        b.paths().seen_roster_file(),
        serde_json::to_vec_pretty(&rotated).unwrap(),
    )
    .unwrap();
    let refused = b.seal_registry_credential("work", "gemini", SECRET);
    log.record(format!("B seals under the old UMK: {refused:?}"));
    assert!(
        matches!(refused, Err(VaultError::StaleUmkEpoch { held, seen })
            if held == held_epoch && seen == rotated.umk_epoch),
        "a device that has seen a later UMK epoch must not seal under the old UMK; {}",
        log.context()
    );
    let projection = b.seal_projection(&a_id, "launch-while-stale", SECRET);
    log.record(format!(
        "B seals a projection under the old UMK: {:?}",
        projection.as_ref().map(Vec::len)
    ));
    assert!(
        matches!(projection, Err(VaultError::StaleUmkEpoch { .. })),
        "a projection is sealed under the UMK too and must be refused as well; {}",
        log.context()
    );

    std::fs::write(
        b.paths().seen_roster_file(),
        serde_json::to_vec_pretty(&b.read_devices().unwrap()).unwrap(),
    )
    .unwrap();
    b.seal_registry_credential("work", "gemini", SECRET).unwrap();
    b.seal_projection(&a_id, "launch-current", SECRET).unwrap();
}

/// C, revoked by A: what A seals afterwards does not open for C, and C's
/// device key unwraps no entry of A's rotated roster, which does not list
/// C.
#[test]
fn a_revoked_device_key_opens_nothing_sealed_after_the_revocation() {
    let log = TestLog::new("revoked-key");
    let Fleet {
        _dirs,
        a,
        mut c,
        sealed_by_a_after,
        ..
    } = fleet_with_c_revoked();
    let rotated = synced(&a);
    let c_id = c.read_this_device().unwrap().id;
    assert!(!rotated.contains(&c_id), "{}", log.context());

    let from_a = a.read_sealed_object(&sealed_by_a_after).unwrap().unwrap();
    let opened = c.open_sealed_object(&from_a);
    log.record(format!(
        "C opens what A sealed after the revoke: {:?}",
        opened.as_ref().map(Vec::len)
    ));
    assert!(
        opened.is_err(),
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

/// B missed A's revocation of C and goes on changing its own roster at the
/// old UMK epoch until its version passes A's; it then approves H, which
/// holds A's vault and its rotated roster. B's grant hands H the old UMK,
/// which the revoked C holds: H must refuse it, however late its version,
/// and nothing is written.
#[test]
fn a_join_refuses_a_roster_from_a_device_that_missed_the_revocation() {
    let log = TestLog::new("join-stale-epoch");
    let Fleet {
        _dirs, a, mut b, c, ..
    } = fleet_with_c_revoked();
    let held = a.read_devices().unwrap();

    // H holds a copy of A's vault: its key and its rotated roster.
    let dir_h = tempfile::tempdir().unwrap();
    let h_vault = dir_h.path().join("credentials").join("vault");
    std::fs::create_dir_all(&h_vault).unwrap();
    for name in ["umk.json", "devices.json"] {
        std::fs::copy(a.paths().vault_dir().join(name), h_vault.join(name)).unwrap();
    }
    let held_roster = std::fs::read(h_vault.join("devices.json")).unwrap();

    let b_id = b.read_this_device().unwrap().id;
    let mut renames = 0;
    while b.read_devices().unwrap().roster_version < held.roster_version {
        renames += 1;
        b.rename_device(&b_id, &format!("device-b-{renames}")).unwrap();
    }
    let (generated, grant) = grant_from(&mut b, "device-h");
    log.record(format!(
        "H holds v{} epoch {}; B's grant carries v{} epoch {} after {renames} renames",
        held.roster_version, held.umk_epoch, grant.roster.roster_version, grant.roster.umk_epoch
    ));
    assert!(
        grant.roster.roster_version > held.roster_version,
        "{}",
        log.context()
    );
    assert!(grant.roster.umk_epoch < held.umk_epoch, "{}", log.context());
    // The stale grant hands H the UMK the revoked device C still holds.
    let c_umk = {
        let wrapped = c.read_wrapped().unwrap();
        let ruk = PassphraseBackend::from_wrapped(&wrapped, PASS_C).root_unlock_key().unwrap();
        let this = c.read_this_device().unwrap();
        let keys = this.unlock(&ruk).unwrap();
        let entry = c.read_devices().unwrap().get(&this.id).unwrap().clone();
        unwrap_with_recipient(&keys.x25519, &entry.wrapped_umk).unwrap()
    };
    let granted =
        unwrap_with_recipient(&generated.keypair.x25519, &grant.upload.wrapped_umk).unwrap();
    assert_eq!(
        granted.as_bytes(),
        c_umk.as_bytes(),
        "the stale grant carries the UMK the revoked device holds; {}",
        log.context()
    );

    let mut h = Vault::open(dir_h.path().join("credentials"));
    let joined = h.join_with_grant(generated, &grant, PASS_H);
    log.record(format!("H joins with B's grant: {joined:?}"));
    assert!(
        matches!(joined, Err(VaultError::RosterRefused(_))),
        "a roster at an older UMK epoch must be refused; {}",
        log.context()
    );
    assert!(!h.is_device(), "{}", log.context());
    assert_eq!(
        std::fs::read(h_vault.join("devices.json")).unwrap(),
        held_roster,
        "{}",
        log.context()
    );
}
