// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The device roster a relay carries cannot add a device to the vault
//! (`specs/Credential-Threat-Model.md` control 12, T6).
//!
//! A grant's roster travels through the enrollment relay, which holds no key.
//! Before this was enforced, the joining device verified only its own entry
//! and stored the rest as the relay delivered it; a later `device revoke` on
//! that host then wrapped the new UMK to every entry, a planted X25519 key
//! included, and the next approval shipped that roster back through the
//! relay. These tests pin the four properties that close it:
//!
//! - a join refuses a roster with an entry the vault identity did not sign,
//!   or one the relay changed after the approving device signed it;
//! - a revoke wraps the new UMK only to entries whose signature verifies;
//! - a join refuses a roster older than the signed one the host holds;
//! - the ordinary join, revoke and approve cycle still works (the control).
//!
//! No mocks: real vault directories in temp dirs and the real device, wrap and
//! AEAD code. The relay is a JSON round trip of the grant, plus whatever it
//! chooses to change in it.

use ah_vault::{
    DeviceRecord, EnrollmentGrant, GeneratedDevice, PassphraseBackend, ProvenanceSigner,
    SealedObject, Vault, generate_device, new_enrollment_request, sign_device_invite,
};
use ah_vault_crypto::wrap::unwrap_with_recipient;

const PASS_A: &str = "first-device-passphrase";
const PASS_B: &str = "second-device-own-passphrase";
const PASS_C: &str = "third-device-own-passphrase";
const PASS_D: &str = "fourth-device-own-passphrase";
const PASS_H: &str = "copied-host-own-passphrase";
const SECRET: &[u8] = br#"{"token":"invented-roster-test-secret"}"#;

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
            "ah-vault-roster-signatures-{name}-{}-{nonce}.log",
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

/// The first device of a new vault, in its own temp dir.
fn first_device(name: &str) -> (tempfile::TempDir, Vault) {
    let dir = tempfile::tempdir().unwrap();
    let mut vault = Vault::open(dir.path().join("credentials"));
    vault.create_first_device(PASS_A, name).unwrap();
    (dir, vault)
}

/// A grant from `approver` for a fresh keypair named `name`, with that
/// keypair, after the relay's JSON round trip.
fn grant_from(approver: &mut Vault, name: &str) -> (GeneratedDevice, EnrollmentGrant) {
    let generated = generate_device();
    let request = new_enrollment_request(&generated, name);
    let grant = approver
        .approve_enrollment_grant(&request, &request.computed_fingerprint())
        .unwrap();
    (generated, relay(&grant))
}

/// What the relay stores and hands back: the grant as JSON.
fn relay(grant: &EnrollmentGrant) -> EnrollmentGrant {
    serde_json::from_slice(&serde_json::to_vec(grant).unwrap()).unwrap()
}

/// A new device of `approver`'s vault in its own temp dir, joined under
/// `passphrase`.
fn joined(approver: &mut Vault, name: &str, passphrase: &str) -> (tempfile::TempDir, Vault) {
    let (generated, grant) = grant_from(approver, name);
    let dir = tempfile::tempdir().unwrap();
    let mut vault = Vault::open(dir.path().join("credentials"));
    vault.join_with_grant(generated, &grant, passphrase).unwrap();
    (dir, vault)
}

/// The kinds of entry a relay can plant in a roster: an X25519 key of its
/// own, with no signature, with a signature by an identity of its own, or
/// with a genuine signature lifted from another entry.
#[derive(Clone, Copy, Debug)]
enum Planted {
    Unsigned,
    SignedByAStranger,
    LiftedSignature,
}

const PLANTED: [Planted; 3] = [
    Planted::Unsigned,
    Planted::SignedByAStranger,
    Planted::LiftedSignature,
];

/// A roster entry for `attacker`'s keys, as the relay would plant it.
/// `genuine` is a real (invited) entry of the roster it goes into: the planted
/// one starts as its copy, so that it has every field a roster entry has, and
/// the lifted variant keeps its signature.
fn planted_entry(
    kind: Planted,
    attacker: &GeneratedDevice,
    genuine: &DeviceRecord,
) -> DeviceRecord {
    let x25519_public = attacker.x25519_public();
    let ed25519_public = attacker.ed25519_public();
    let mut planted = genuine.clone();
    planted.id = "a11ce000000000000000000000000000".to_string();
    planted.name = "laptop".to_string();
    planted.x25519_public = x25519_public;
    planted.ed25519_public = ed25519_public;
    // Whatever the relay likes: it cannot wrap the UMK, it wants a device to
    // wrap it to its key.
    planted.wrapped_umk = vec![0x5a; 80];
    planted.inviter_signature = match kind {
        Planted::Unsigned => Vec::new(),
        Planted::SignedByAStranger => sign_device_invite(
            &ProvenanceSigner::generate(),
            &x25519_public,
            &ed25519_public,
        )
        .to_vec(),
        Planted::LiftedSignature => genuine.inviter_signature.clone(),
    };
    planted
}

/// Every key the attacker can unwrap from the roster stored at `path`.
fn keys_the_attacker_unwraps(
    path: &std::path::Path,
    attacker: &GeneratedDevice,
) -> Vec<ah_vault_crypto::SymmetricKey> {
    let roster: ah_vault::DeviceRoster =
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    roster
        .devices
        .iter()
        .filter(|entry| entry.x25519_public == attacker.x25519_public())
        .filter_map(|entry| {
            unwrap_with_recipient(&attacker.keypair.x25519, &entry.wrapped_umk).ok()
        })
        .collect()
}

/// The device keypair of `vault`, a joined or created device, opened with its
/// passphrase.
fn device_keypair(vault: &Vault, passphrase: &str) -> ah_vault::DeviceKeypair {
    let wrapped = vault.read_wrapped().unwrap();
    let ruk = PassphraseBackend::from_wrapped(&wrapped, passphrase).root_unlock_key().unwrap();
    vault.read_this_device().unwrap().unlock(&ruk).unwrap()
}

/// A relay that plants a device in the roster of a grant (unsigned, signed by
/// another identity, or carrying a signature lifted from a genuine entry)
/// gets the join refused, and the joining host writes nothing. The joining
/// device checks every entry, not only its own, and `--vault-fingerprint`
/// cannot help here: the identity keys are genuine.
#[test]
fn a_join_refuses_a_roster_with_a_planted_entry() {
    let log = TestLog::new("planted-entry");
    let (_dir_a, mut a) = first_device("device-a");
    a.seal_registry_credential("work", "claude", SECRET).unwrap();

    for kind in PLANTED {
        let attacker = generate_device();
        let (generated, mut grant) = grant_from(&mut a, "device-b");
        let genuine = grant.roster.get(&generated.id).unwrap().clone();
        grant.roster.devices.push(planted_entry(kind, &attacker, &genuine));
        let grant = relay(&grant);

        let dir_b = tempfile::tempdir().unwrap();
        let mut b = Vault::open(dir_b.path().join("credentials"));
        let joined = b.join_with_grant(generated, &grant, PASS_B);
        log.record(format!("{kind:?}: join returned {joined:?}"));
        assert!(
            joined.is_err(),
            "a roster with a {kind:?} planted entry must be refused; {}",
            log.context()
        );
        assert!(
            !b.is_initialized() && !b.paths().devices_file().exists(),
            "a refused join writes nothing ({kind:?}); {}",
            log.context()
        );
    }
}

/// The roster is signed as a whole: a relay that duplicates a genuine entry
/// under another id, drops an entry, renames one or swaps the UMK wrapped to
/// one gets the join refused, although every entry's own signature (which
/// covers only that device's keys) still verifies.
#[test]
fn a_join_refuses_a_roster_the_relay_changed_after_signing() {
    let log = TestLog::new("changed-after-signing");
    let (_dir_a, mut a) = first_device("device-a");
    // A second device, so that there is an entry to drop that is not the
    // joiner's own.
    let (_dir_c, _c) = joined(&mut a, "device-c", PASS_C);

    type Change = fn(&mut EnrollmentGrant, &str);
    let changes: [(&str, Change); 4] = [
        ("duplicate an entry under another id", |grant, _| {
            let mut copy = grant.roster.devices[0].clone();
            copy.id = "d0b1e000000000000000000000000000".to_string();
            grant.roster.devices.push(copy);
        }),
        ("drop an entry", |grant, joiner| {
            let other = grant.roster.devices.iter().position(|d| d.id != joiner).unwrap();
            grant.roster.devices.remove(other);
        }),
        ("rename an entry", |grant, joiner| {
            let other = grant.roster.devices.iter_mut().find(|d| d.id != joiner).unwrap();
            other.name = "the-device-to-revoke".to_string();
        }),
        ("swap the wrapped UMK of an entry", |grant, joiner| {
            let other = grant.roster.devices.iter_mut().find(|d| d.id != joiner).unwrap();
            other.wrapped_umk = vec![0x5a; other.wrapped_umk.len()];
        }),
    ];
    for (what, change) in changes {
        let (generated, mut grant) = grant_from(&mut a, "device-b");
        change(&mut grant, &generated.id);
        let grant = relay(&grant);
        let dir_b = tempfile::tempdir().unwrap();
        let mut b = Vault::open(dir_b.path().join("credentials"));
        let joined = b.join_with_grant(generated, &grant, PASS_B);
        log.record(format!("{what}: join returned {joined:?}"));
        assert!(
            joined.is_err(),
            "a relay that may {what} must get the join refused; {}",
            log.context()
        );
        assert!(
            !b.is_initialized(),
            "a refused join writes nothing; {}",
            log.context()
        );
    }
}

/// A roster poisoned before joins checked every entry (the state a host is
/// left in by an earlier join through a malicious relay) never gets the new
/// UMK wrapped to its planted key on `device revoke`: the planted key opens
/// neither the rotated vault nor anything sealed after the revoke, while the
/// revoking device's own entry carries the new UMK.
#[test]
fn a_revoke_never_wraps_the_new_umk_to_an_unverified_roster_entry() {
    let log = TestLog::new("revoke-unverified");
    for kind in PLANTED {
        let (_dir_a, mut a) = first_device("device-a");
        let a_id = a.read_this_device().unwrap().id;
        let (_dir_b, mut b) = joined(&mut a, "device-b", PASS_B);
        let b_id = b.read_this_device().unwrap().id;

        // Plant the entry in B's stored roster, as a pre-check join left it.
        let attacker = generate_device();
        let roster_path = b.paths().devices_file();
        let mut roster = b.read_devices().unwrap();
        let genuine = roster.get(&b_id).unwrap().clone();
        roster.devices.push(planted_entry(kind, &attacker, &genuine));
        std::fs::write(&roster_path, serde_json::to_vec_pretty(&roster).unwrap()).unwrap();

        let revoked = b.revoke_device_with_passphrase(&a_id, PASS_B);
        log.record(format!("{kind:?}: revoke returned {revoked:?}"));
        revoked.unwrap();
        let id = b.seal_registry_credential("work", "codex", SECRET).unwrap();
        let sealed: SealedObject = b.read_sealed_object(&id).unwrap().unwrap();

        // The revoking device still holds the new UMK through its own entry.
        let b_keys = device_keypair(&b, PASS_B);
        let b_entry = b.read_devices().unwrap().get(&b_id).unwrap().clone();
        let b_umk = unwrap_with_recipient(&b_keys.x25519, &b_entry.wrapped_umk).unwrap();
        assert_eq!(sealed.open(&b_umk).unwrap(), SECRET, "{}", log.context());

        let stolen = keys_the_attacker_unwraps(&roster_path, &attacker);
        log.record(format!(
            "{kind:?}: attacker unwrapped {} key(s)",
            stolen.len()
        ));
        for key in &stolen {
            assert!(
                sealed.open(key).is_err(),
                "the planted {kind:?} key must not open what is sealed after the revoke; {}",
                log.context()
            );
        }
    }
}

/// A host that holds a signed roster of its vault refuses a grant whose
/// roster is older: here a stale approver's view, which still lists a device
/// the vault revoked since. Nothing is written; a grant from a current
/// device of the same vault then joins.
#[test]
fn a_join_refuses_a_roster_older_than_the_held_roster() {
    let log = TestLog::new("rollback");
    let (dir_a, mut a) = first_device("device-a");
    // R is approved, then B, which therefore holds a roster listing R.
    let (_dir_r, r) = joined(&mut a, "device-r", PASS_C);
    let r_id = r.read_this_device().unwrap().id;
    let (_dir_b, mut b) = joined(&mut a, "device-b", PASS_B);
    // A revokes R, then approves one more device: A's roster moves on, B's
    // does not (rosters reach other devices only in grants).
    a.revoke_device_with_passphrase(&r_id, PASS_A).unwrap();
    let (_dir_x, _x) = joined(&mut a, "device-x", PASS_D);

    // H holds a copy of A's vault (its key and its current roster) and is no
    // device of it.
    let dir_h = tempfile::tempdir().unwrap();
    let h_vault = dir_h.path().join("credentials").join("vault");
    std::fs::create_dir_all(&h_vault).unwrap();
    let a_vault = dir_a.path().join("credentials").join("vault");
    for name in ["umk.json", "devices.json"] {
        std::fs::copy(a_vault.join(name), h_vault.join(name)).unwrap();
    }
    let held_roster = std::fs::read(h_vault.join("devices.json")).unwrap();
    let held_key = std::fs::read(h_vault.join("umk.json")).unwrap();

    // B, stale, approves H: its roster still lists R.
    let (generated, grant) = grant_from(&mut b, "device-h");
    assert!(grant.roster.contains(&r_id), "the stale roster lists R");
    let mut h = Vault::open(dir_h.path().join("credentials"));
    let joined_stale = h.join_with_grant(generated, &grant, PASS_H);
    log.record(format!("stale grant: join returned {joined_stale:?}"));
    assert!(
        joined_stale.is_err(),
        "a roster older than the one the host holds must be refused; {}",
        log.context()
    );
    assert!(!h.is_device(), "{}", log.context());
    assert_eq!(
        std::fs::read(h_vault.join("devices.json")).unwrap(),
        held_roster
    );
    assert_eq!(std::fs::read(h_vault.join("umk.json")).unwrap(), held_key);

    // A current device's grant joins, and R is not on it.
    let (generated, grant) = grant_from(&mut a, "device-h");
    let mut h = Vault::open(dir_h.path().join("credentials"));
    let joined_current = h.join_with_grant(generated, &grant, PASS_H);
    log.record(format!("current grant: join returned {joined_current:?}"));
    joined_current.unwrap();
    assert!(
        !h.read_devices().unwrap().contains(&r_id),
        "{}",
        log.context()
    );
}

/// The control: the ordinary cycle across four devices still works with every
/// check in place. A creates the vault; B joins from A; C joins from B (so
/// C's roster carries A's first-device entry and B's, both checked); C
/// revokes A; B's entry on C's roster carries the new UMK, A's key opens
/// nothing sealed afterwards; C approves D, which opens what C sealed.
#[test]
fn a_signed_roster_survives_join_revoke_and_approve() {
    let log = TestLog::new("control");
    let (_dir_a, mut a) = first_device("device-a");
    let a_id = a.read_this_device().unwrap().id;
    let a_keys = device_keypair(&a, PASS_A);
    let (_dir_b, mut b) = joined(&mut a, "device-b", PASS_B);
    let b_id = b.read_this_device().unwrap().id;
    let (_dir_c, mut c) = joined(&mut b, "device-c", PASS_C);
    assert_eq!(
        c.read_devices().unwrap().devices.len(),
        3,
        "{}",
        log.context()
    );

    c.revoke_device_with_passphrase(&a_id, PASS_C).unwrap();
    let roster = c.read_devices().unwrap();
    log.record(format!(
        "after revoke: {} device(s), epoch {}",
        roster.devices.len(),
        roster.umk_epoch
    ));
    assert!(!roster.contains(&a_id), "{}", log.context());
    assert_eq!(roster.devices.len(), 2, "{}", log.context());
    assert_eq!(roster.umk_epoch, 2, "{}", log.context());

    let id = c.seal_registry_credential("work", "claude", SECRET).unwrap();
    let sealed = c.read_sealed_object(&id).unwrap().unwrap();

    // B's entry on C's roster carries the new UMK.
    let b_keys = device_keypair(&b, PASS_B);
    let b_umk =
        unwrap_with_recipient(&b_keys.x25519, &roster.get(&b_id).unwrap().wrapped_umk).unwrap();
    assert_eq!(sealed.open(&b_umk).unwrap(), SECRET, "{}", log.context());
    // A's own old wrapping opens the old UMK only, which opens nothing new.
    let a_old = a.read_devices().unwrap().get(&a_id).unwrap().clone();
    let a_umk = unwrap_with_recipient(&a_keys.x25519, &a_old.wrapped_umk).unwrap();
    assert!(sealed.open(&a_umk).is_err(), "{}", log.context());

    // C approves D after the revoke; D joins and opens C's object.
    let (_dir_d, mut d) = joined(&mut c, "device-d", PASS_D);
    let d_roster = d.read_devices().unwrap();
    assert_eq!(d_roster.devices.len(), 3, "{}", log.context());
    assert_eq!(d_roster.umk_epoch, 2, "{}", log.context());
    assert_eq!(
        d.open_sealed_object(&sealed).unwrap(),
        SECRET,
        "{}",
        log.context()
    );
}
