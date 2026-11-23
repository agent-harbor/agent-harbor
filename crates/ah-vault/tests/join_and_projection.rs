// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Self-Hosted-Fleet M7 (G2): a second device joins an existing vault from an
//! approver's grant, and a launching device seals a projection for one
//! enrolled device.
//!
//! No mocks: two real vault directories in temp dirs, the real device, wrap
//! and AEAD code. The "relay" between them is a JSON round trip of the grant,
//! which is exactly what the relay stores (ciphertext and public keys).

use ah_vault::{
    EnrollmentGrant, Vault, VaultError, generate_device, new_enrollment_request, object_id,
};

const PASS_A: &str = "first-device-passphrase";
const PASS_B: &str = "second-device-own-passphrase";

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

/// Device A creates the vault and seals a credential; B requests enrollment, A
/// approves with the fingerprint the operator compared, B joins.
fn joined_pair() -> (tempfile::TempDir, tempfile::TempDir, Vault, Vault, String) {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let mut a = Vault::open(dir_a.path().join("credentials"));
    a.create_first_device(PASS_A, "device-a").unwrap();
    a.seal_registry_credential("work", "claude", br#"{"token":"invented-secret-value"}"#)
        .unwrap();

    let generated = generate_device();
    let device_id = generated.id.clone();
    let request = new_enrollment_request(&generated, "device-b");
    let fingerprint = request.computed_fingerprint();
    let grant = a.approve_enrollment_grant(&request, &fingerprint).unwrap();
    // The relay stores and returns the grant as JSON.
    let grant: EnrollmentGrant =
        serde_json::from_slice(&serde_json::to_vec(&grant).unwrap()).unwrap();

    let mut b = Vault::open(dir_b.path().join("credentials"));
    b.join_with_grant(generated, &grant, PASS_B).unwrap();
    (dir_a, dir_b, a, b, device_id)
}

#[test]
fn a_joined_device_unlocks_with_its_own_passphrase_and_opens_the_vaults_objects() {
    let (_a_dir, _b_dir, a, mut b, device_id) = joined_pair();
    assert!(b.is_unlocked());
    assert!(b.read_devices().unwrap().contains(&device_id));
    assert_eq!(a.read_devices().unwrap().devices.len(), 2);

    // B opens an object sealed on A once it holds the bytes (here: a copy of
    // the sealed file, as the sync client would install it).
    let sealed = a.read_sealed_object(&object_id("work", "claude")).unwrap().unwrap();
    let plaintext = b.open_sealed_object(&sealed).unwrap();
    assert!(contains(&plaintext, b"invented-secret-value"));

    // B locks and unlocks with ITS passphrase; A's passphrase does not open B.
    b.lock();
    assert!(b.unlock(PASS_A).is_err());
    b.unlock(PASS_B).unwrap();
    assert!(b.is_unlocked());
}

#[test]
fn a_fingerprint_mismatch_aborts_the_approval() {
    let dir_a = tempfile::tempdir().unwrap();
    let mut a = Vault::open(dir_a.path().join("credentials"));
    a.create_first_device(PASS_A, "device-a").unwrap();
    let request = new_enrollment_request(&generate_device(), "device-b");
    let other = new_enrollment_request(&generate_device(), "device-c").computed_fingerprint();
    assert!(matches!(
        a.approve_enrollment_grant(&request, &other),
        Err(VaultError::FingerprintMismatch)
    ));
    assert_eq!(
        a.read_devices().unwrap().devices.len(),
        1,
        "nothing was enrolled"
    );
}

#[test]
fn a_grant_for_another_device_or_an_existing_vault_is_refused() {
    let dir_a = tempfile::tempdir().unwrap();
    let mut a = Vault::open(dir_a.path().join("credentials"));
    a.create_first_device(PASS_A, "device-a").unwrap();
    let generated = generate_device();
    let request = new_enrollment_request(&generated, "device-b");
    let grant = a.approve_enrollment_grant(&request, &request.computed_fingerprint()).unwrap();

    // Another keypair cannot use B's grant.
    let dir_c = tempfile::tempdir().unwrap();
    let mut c = Vault::open(dir_c.path().join("credentials"));
    assert!(c.join_with_grant(generate_device(), &grant, PASS_B).is_err());
    assert!(!c.is_initialized(), "a refused join writes nothing");

    // A host that already has a vault never joins over it.
    let mut a_again = Vault::open(dir_a.path().join("credentials"));
    assert!(matches!(
        a_again.join_with_grant(generated, &grant, PASS_B),
        Err(VaultError::AlreadyExists)
    ));
}

/// A host holding a copy of A's `umk.json` (no device record of its own) is
/// initialized but not a device; a grant of A's vault makes it one, under its
/// own passphrase, keeping its sealed objects and its sync ledger
/// (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § The proxy host's vault
/// device, decision Q49).
#[test]
fn a_host_holding_a_copied_vault_joins_that_vault() {
    let dir_a = tempfile::tempdir().unwrap();
    let mut a = Vault::open(dir_a.path().join("credentials"));
    a.create_first_device(PASS_A, "device-a").unwrap();
    a.seal_registry_credential("work", "claude", br#"{"token":"invented-secret-value"}"#)
        .unwrap();

    let dir_b = tempfile::tempdir().unwrap();
    let b_vault = dir_b.path().join("credentials").join("vault");
    std::fs::create_dir_all(b_vault.join("objects")).unwrap();
    let a_vault = dir_a.path().join("credentials").join("vault");
    std::fs::copy(a_vault.join("umk.json"), b_vault.join("umk.json")).unwrap();
    let id = object_id("work", "claude");
    std::fs::copy(
        a_vault.join("objects").join(format!("{id}.json")),
        b_vault.join("objects").join(format!("{id}.json")),
    )
    .unwrap();
    let ledger = "# kept by the copied vault\n";
    std::fs::write(b_vault.join("sync-state.toml"), ledger).unwrap();

    let mut b = Vault::open(dir_b.path().join("credentials"));
    assert!(
        b.is_initialized() && !b.is_device(),
        "a copy is not a device"
    );
    assert_eq!(
        b.vault_fingerprint().unwrap(),
        a.vault_fingerprint().unwrap()
    );

    let generated = generate_device();
    let device_id = generated.id.clone();
    let request = new_enrollment_request(&generated, "device-b");
    let grant = a.approve_enrollment_grant(&request, &request.computed_fingerprint()).unwrap();
    b.join_with_grant(generated, &grant, PASS_B).unwrap();
    assert!(b.is_device());
    assert_eq!(b.read_this_device().unwrap().id, device_id);
    assert!(a.read_devices().unwrap().contains(&device_id), "A knows B");
    assert_eq!(
        std::fs::read_to_string(b_vault.join("sync-state.toml")).unwrap(),
        ledger,
        "the ledger of the copy is kept"
    );
    b.lock();
    assert!(
        b.unlock(PASS_A).is_err(),
        "the copied wrapping was replaced"
    );
    b.unlock(PASS_B).unwrap();
    let plaintext = b.open_object(&id).unwrap();
    assert!(contains(&plaintext, b"invented-secret-value"));

    // Once a device, it never joins again.
    let again = generate_device();
    let request = new_enrollment_request(&again, "device-b-again");
    let grant = a.approve_enrollment_grant(&request, &request.computed_fingerprint()).unwrap();
    assert!(matches!(
        b.join_with_grant(again, &grant, PASS_B),
        Err(VaultError::AlreadyExists)
    ));
}

/// A grant of another vault than the copy a host holds is refused and
/// changes nothing (decision Q49).
#[test]
fn a_host_holding_a_copied_vault_refuses_a_grant_of_another_vault() {
    let dir_a = tempfile::tempdir().unwrap();
    let mut a = Vault::open(dir_a.path().join("credentials"));
    a.create_first_device(PASS_A, "device-a").unwrap();
    let dir_other = tempfile::tempdir().unwrap();
    let mut other = Vault::open(dir_other.path().join("credentials"));
    other.create_first_device("another-vault-passphrase", "other").unwrap();

    let dir_b = tempfile::tempdir().unwrap();
    let b_vault = dir_b.path().join("credentials").join("vault");
    std::fs::create_dir_all(&b_vault).unwrap();
    let copied = dir_a.path().join("credentials").join("vault").join("umk.json");
    std::fs::copy(&copied, b_vault.join("umk.json")).unwrap();
    let before = std::fs::read(b_vault.join("umk.json")).unwrap();

    let generated = generate_device();
    let request = new_enrollment_request(&generated, "device-b");
    let grant = other
        .approve_enrollment_grant(&request, &request.computed_fingerprint())
        .unwrap();
    let mut b = Vault::open(dir_b.path().join("credentials"));
    let refused = b.join_with_grant(generated, &grant, PASS_B);
    assert!(
        matches!(&refused, Err(VaultError::Malformed(reason)) if reason.contains("another vault")),
        "{refused:?}"
    );
    assert!(!b.is_device());
    assert_eq!(std::fs::read(b_vault.join("umk.json")).unwrap(), before);
    assert!(!b_vault.join("devices.json").exists());
}

#[test]
fn a_tampered_grant_is_refused() {
    let dir_a = tempfile::tempdir().unwrap();
    let mut a = Vault::open(dir_a.path().join("credentials"));
    a.create_first_device(PASS_A, "device-a").unwrap();
    let generated = generate_device();
    let request = new_enrollment_request(&generated, "device-b");
    let mut grant = a.approve_enrollment_grant(&request, &request.computed_fingerprint()).unwrap();
    // A relay substituting the identity (its own vault) breaks the inviter
    // signature check.
    grant.upload.identity_ed25519_public[0] ^= 0xff;
    let dir_b = tempfile::tempdir().unwrap();
    let mut b = Vault::open(dir_b.path().join("credentials"));
    assert!(b.join_with_grant(generated, &grant, PASS_B).is_err());
    assert!(!b.is_initialized());
}

#[test]
fn a_projection_opens_only_on_its_device_and_only_for_its_launch() {
    let (_a_dir, _b_dir, mut a, mut b, device_id) = joined_pair();
    let envelope = a
        .seal_projection(&device_id, "launch-1", b"CLAUDE-TOKEN-invented-0001")
        .unwrap();
    assert!(!contains(&envelope, b"CLAUDE-TOKEN-invented-0001"));

    let opened = b.open_projection("launch-1", &envelope).unwrap();
    assert_eq!(opened, b"CLAUDE-TOKEN-invented-0001");

    // Another launch context is refused; so is the sealing device itself.
    assert!(b.open_projection("launch-2", &envelope).is_err());
    assert!(a.open_projection("launch-1", &envelope).is_err());
    // A device that is not in the roster cannot be a target.
    assert!(matches!(
        a.seal_projection("no-such-device", "launch-1", b"x"),
        Err(VaultError::DeviceNotFound(_))
    ));
}

// -----------------------------------------------------------------------------
// Moving a held vault aside (Self-Hosted-Fleet.md §3.2.2)
// -----------------------------------------------------------------------------

/// A per-test log file (AGENTS.md: each test writes its own; it is kept only
/// when the test fails, and its path is in the failure message).
struct TestLog(std::path::PathBuf);

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-vault-move-aside-{name}-{}.log",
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

/// A grant from `approver` for a fresh keypair, with that keypair.
fn grant_from(approver: &mut Vault) -> (ah_vault::GeneratedDevice, EnrollmentGrant) {
    let generated = generate_device();
    let request = new_enrollment_request(&generated, "device-b");
    let grant = approver
        .approve_enrollment_grant(&request, &request.computed_fingerprint())
        .unwrap();
    (generated, grant)
}

/// A host whose `umk.json` is a symlink into a secrets mount holding a copy of
/// device A's: the join moves the **link** aside (its target is untouched and
/// still a copy of A's), writes this device's own `umk.json` as a regular file,
/// keeps the sealed objects, and leaves a device whose vault its own
/// passphrase opens.
#[cfg(unix)]
#[test]
fn a_symlinked_copy_is_moved_aside_and_its_target_is_untouched() {
    let log = TestLog::new("symlinked-copy");
    let dir_a = tempfile::tempdir().unwrap();
    let mut a = Vault::open(dir_a.path().join("credentials"));
    a.create_first_device(PASS_A, "device-a").unwrap();
    a.seal_registry_credential("work", "claude", br#"{"token":"invented-secret-value"}"#)
        .unwrap();

    let dir_b = tempfile::tempdir().unwrap();
    let secrets = dir_b.path().join("secrets");
    std::fs::create_dir_all(&secrets).unwrap();
    let target = secrets.join("umk.json");
    std::fs::copy(a.paths().umk_file(), &target).unwrap();
    let target_before = std::fs::read(&target).unwrap();
    let b_vault = dir_b.path().join("credentials").join("vault");
    std::fs::create_dir_all(b_vault.join("objects")).unwrap();
    std::os::unix::fs::symlink(&target, b_vault.join("umk.json")).unwrap();
    let object = format!("{}.json", object_id("work", "claude"));
    std::fs::copy(
        a.paths().objects_dir().join(&object),
        b_vault.join("objects").join(&object),
    )
    .unwrap();

    let mut b = Vault::open(dir_b.path().join("credentials"));
    assert!(b.is_initialized() && !b.is_device(), "{}", log.context());
    assert!(
        !b.opens_as_this_device(PASS_A).unwrap(),
        "a copy is not a device"
    );
    let (generated, grant) = grant_from(&mut a);
    let moved = b
        .join_with_grant_moving_aside(generated, &grant, PASS_B)
        .unwrap()
        .expect("the copy was moved aside");
    log.record(format!("moved aside to {}", moved.display()));

    assert!(
        moved.starts_with(b_vault.join("displaced")),
        "{}",
        log.context()
    );
    let moved_link = moved.join("umk.json");
    assert!(
        std::fs::symlink_metadata(&moved_link).unwrap().file_type().is_symlink(),
        "the link itself was moved: {}",
        log.context()
    );
    assert_eq!(std::fs::read_link(&moved_link).unwrap(), target);
    assert_eq!(
        std::fs::read(&target).unwrap(),
        target_before,
        "target untouched"
    );
    let own = std::fs::symlink_metadata(b_vault.join("umk.json")).unwrap();
    assert!(own.file_type().is_file(), "own umk.json is a regular file");
    assert!(b.is_device());
    assert!(b.opens_as_this_device(PASS_B).unwrap());
    assert!(
        !b.opens_as_this_device(PASS_A).unwrap(),
        "only B's passphrase opens it"
    );
    assert!(
        b_vault.join("objects").join(&object).is_file(),
        "objects stay"
    );
    b.lock();
    b.unlock(PASS_B).unwrap();
    let sealed = b.read_sealed_object(&object_id("work", "claude")).unwrap().unwrap();
    assert!(contains(
        &b.open_sealed_object(&sealed).unwrap(),
        b"invented-secret-value"
    ));
}

/// A whole vault directory of another device placed on this host (its
/// `this-device.json` included) does not open under this host's passphrase as
/// its own; the join moves every membership file aside, together, into one
/// directory, and a second join moves this device's into another.
#[test]
fn a_foreign_device_vault_is_moved_aside_whole() {
    let log = TestLog::new("foreign-device-vault");
    let dir_a = tempfile::tempdir().unwrap();
    let mut a = Vault::open(dir_a.path().join("credentials"));
    a.create_first_device(PASS_A, "device-a").unwrap();

    let dir_b = tempfile::tempdir().unwrap();
    let b_vault = dir_b.path().join("credentials").join("vault");
    std::fs::create_dir_all(&b_vault).unwrap();
    for name in ["umk.json", "this-device.json", "devices.json"] {
        std::fs::copy(a.paths().vault_dir().join(name), b_vault.join(name)).unwrap();
    }
    let mut b = Vault::open(dir_b.path().join("credentials"));
    assert!(b.is_device());
    assert!(
        !b.opens_as_this_device(PASS_B).unwrap(),
        "{}",
        log.context()
    );
    assert!(
        matches!(
            b.join_with_grant(generate_device(), &grant_from(&mut a).1, PASS_B),
            Err(VaultError::AlreadyExists)
        ),
        "the plain join still refuses a device"
    );

    let (generated, grant) = grant_from(&mut a);
    let moved = b.join_with_grant_moving_aside(generated, &grant, PASS_B).unwrap().unwrap();
    log.record(format!("moved aside to {}", moved.display()));
    for name in ["umk.json", "this-device.json", "devices.json"] {
        assert!(
            moved.join(name).is_file(),
            "{name} moved: {}",
            log.context()
        );
    }
    assert!(b.opens_as_this_device(PASS_B).unwrap());

    // A further move gets a directory of its own, never the first one.
    let again = b.move_membership_aside().unwrap().unwrap();
    assert_ne!(again, moved);
    assert!(moved.join("umk.json").is_file(), "the first backup is kept");
    assert!(!b.has_membership_files());
}

/// A grant from another vault than the one a host holds is refused before
/// anything moves: the copy stays where it was, and no backup is made.
#[test]
fn a_grant_from_another_vault_moves_nothing() {
    let log = TestLog::new("another-vault");
    let dir_a = tempfile::tempdir().unwrap();
    let mut a = Vault::open(dir_a.path().join("credentials"));
    a.create_first_device(PASS_A, "device-a").unwrap();
    let dir_other = tempfile::tempdir().unwrap();
    let mut other = Vault::open(dir_other.path().join("credentials"));
    other.create_first_device("another-vault-passphrase", "other").unwrap();

    let dir_b = tempfile::tempdir().unwrap();
    let b_vault = dir_b.path().join("credentials").join("vault");
    std::fs::create_dir_all(&b_vault).unwrap();
    std::fs::copy(a.paths().umk_file(), b_vault.join("umk.json")).unwrap();
    let before = std::fs::read(b_vault.join("umk.json")).unwrap();

    let (generated, grant) = grant_from(&mut other);
    let mut b = Vault::open(dir_b.path().join("credentials"));
    let refused = b.join_with_grant_moving_aside(generated, &grant, PASS_B);
    log.record(format!("{refused:?}"));
    assert!(
        matches!(&refused, Err(VaultError::Malformed(reason)) if reason.contains("another vault")),
        "{}",
        log.context()
    );
    assert_eq!(std::fs::read(b_vault.join("umk.json")).unwrap(), before);
    assert!(!b_vault.join("displaced").exists(), "nothing was moved");
}

/// A host whose whole `vault/` directory is a symlink into a shared mount
/// holding a copy of A's vault: the join refuses to move anything, since every
/// rename and write would land in the shared copy. The target is untouched and
/// no backup directory is made in it.
#[cfg(unix)]
#[test]
fn a_symlinked_vault_directory_is_never_written_through() {
    let log = TestLog::new("symlinked-vault-dir");
    let dir_a = tempfile::tempdir().unwrap();
    let mut a = Vault::open(dir_a.path().join("credentials"));
    a.create_first_device(PASS_A, "device-a").unwrap();

    let dir_b = tempfile::tempdir().unwrap();
    let shared = dir_b.path().join("shared-vault");
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::copy(a.paths().umk_file(), shared.join("umk.json")).unwrap();
    let before = std::fs::read(shared.join("umk.json")).unwrap();
    let credentials = dir_b.path().join("credentials");
    std::fs::create_dir_all(&credentials).unwrap();
    std::os::unix::fs::symlink(&shared, credentials.join("vault")).unwrap();

    let mut b = Vault::open(&credentials);
    assert!(b.vault_dir_is_symlink(), "{}", log.context());
    let (generated, grant) = grant_from(&mut a);
    let refused = b.join_with_grant_moving_aside(generated, &grant, PASS_B);
    log.record(format!("{refused:?}"));
    assert!(
        matches!(&refused, Err(VaultError::Malformed(reason)) if reason.contains("symlink")),
        "{}",
        log.context()
    );
    assert_eq!(std::fs::read(shared.join("umk.json")).unwrap(), before);
    assert!(!shared.join("displaced").exists(), "nothing was moved");
    assert!(
        !shared.join("this-device.json").exists(),
        "nothing was written"
    );
}

/// A pending request can be saved beside a foreign device vault (one the
/// caller found is not this device's own), while the plain save still refuses
/// a host that has a `this-device.json`.
#[test]
fn a_pending_request_is_saved_beside_a_foreign_device_vault() {
    let dir_a = tempfile::tempdir().unwrap();
    let mut a = Vault::open(dir_a.path().join("credentials"));
    a.create_first_device(PASS_A, "device-a").unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let b_vault = dir_b.path().join("credentials").join("vault");
    std::fs::create_dir_all(&b_vault).unwrap();
    for name in ["umk.json", "this-device.json", "devices.json"] {
        std::fs::copy(a.paths().vault_dir().join(name), b_vault.join(name)).unwrap();
    }
    let b = Vault::open(dir_b.path().join("credentials"));
    assert!(!b.opens_as_this_device(PASS_B).unwrap());

    let generated = generate_device();
    let request = new_enrollment_request(&generated, "device-b");
    let pending = ah_vault::PendingDeviceEnrollment::seal(
        &generated,
        &request,
        "https://hub.example",
        None,
        0,
        PASS_B,
    )
    .unwrap();
    assert!(matches!(
        b.save_pending_enrollment(&pending),
        Err(VaultError::AlreadyExists)
    ));
    b.save_pending_enrollment_beside_foreign_vault(&pending).unwrap();
    assert_eq!(
        b.pending_enrollment().unwrap().map(|saved| saved.request.id),
        Some(request.id)
    );
    // The foreign vault itself is untouched.
    assert_eq!(
        std::fs::read(b_vault.join("this-device.json")).unwrap(),
        std::fs::read(a.paths().this_device_file()).unwrap()
    );
}

/// A copy of `a`'s vault (membership files and sealed objects) whose
/// `umk.json` is replaced by a symlink to a file that does not exist: the
/// state a secrets manager leaves when it stops deploying a linked vault key.
/// Returns the host's credentials directory and the link's (missing) target.
#[cfg(unix)]
fn vault_with_a_dangling_key(
    a: &Vault,
    dir: &std::path::Path,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let credentials = dir.join("credentials");
    let vault_dir = credentials.join("vault");
    std::fs::create_dir_all(vault_dir.join("objects")).unwrap();
    for name in ["this-device.json", "devices.json", "sync-state.toml"] {
        std::fs::copy(a.paths().vault_dir().join(name), vault_dir.join(name)).unwrap();
    }
    // A vault without sealed objects has no `objects/` directory yet.
    if let Ok(entries) = std::fs::read_dir(a.paths().objects_dir()) {
        for entry in entries.flatten() {
            std::fs::copy(
                entry.path(),
                vault_dir.join("objects").join(entry.file_name()),
            )
            .unwrap();
        }
    }
    let target = dir.join("secrets-mount").join("vault").join("umk.json");
    std::os::unix::fs::symlink(&target, vault_dir.join("umk.json")).unwrap();
    (credentials, target)
}

/// `umk_is_dangling_symlink` is true exactly for a link whose target does
/// not exist: not for a readable link, a regular file (readable, or not
/// parseable), an absent file, or a link loop; and the key of a dangling link
/// reads as an error, never as a vault.
#[cfg(unix)]
#[test]
fn only_a_link_to_nothing_is_a_dangling_vault_key() {
    let log = TestLog::new("dangling-classification");
    let dir_a = tempfile::tempdir().unwrap();
    let mut a = Vault::open(dir_a.path().join("credentials"));
    a.create_first_device(PASS_A, "device-a").unwrap();

    let dir = tempfile::tempdir().unwrap();
    let credentials = dir.path().join("credentials");
    let vault_dir = credentials.join("vault");
    std::fs::create_dir_all(&vault_dir).unwrap();
    let umk = vault_dir.join("umk.json");
    let host = Vault::open(&credentials);

    assert!(!host.umk_is_dangling_symlink(), "absent: {}", log.context());

    std::fs::write(&umk, b"not json").unwrap();
    assert!(!host.umk_is_dangling_symlink(), "a malformed regular file");
    assert!(host.vault_fingerprint().is_err());
    std::fs::remove_file(&umk).unwrap();

    std::fs::copy(a.paths().umk_file(), &umk).unwrap();
    assert!(!host.umk_is_dangling_symlink(), "a readable regular file");
    std::fs::remove_file(&umk).unwrap();

    let target = dir.path().join("umk-target.json");
    std::fs::copy(a.paths().umk_file(), &target).unwrap();
    std::os::unix::fs::symlink(&target, &umk).unwrap();
    assert!(
        !host.umk_is_dangling_symlink(),
        "a link to an existing file"
    );
    assert_eq!(
        host.vault_fingerprint().unwrap(),
        a.vault_fingerprint().unwrap()
    );

    std::fs::remove_file(&target).unwrap();
    assert!(host.umk_is_dangling_symlink(), "a link to nothing");
    assert!(!host.is_initialized(), "a dangling key is no vault");
    let read = host.vault_fingerprint();
    log.record(format!("dangling key reads as {read:?}"));
    assert!(read.is_err(), "{}", log.context());
    std::fs::remove_file(&umk).unwrap();

    // A link loop fails with ELOOP, not NotFound: an unreadable key, not a
    // missing one.
    std::os::unix::fs::symlink(&umk, &umk).unwrap();
    assert!(!host.umk_is_dangling_symlink(), "a link loop");
}

/// The roster of a held vault whose key is gone pins a join by the devices
/// the vault identity invited: a grant of that vault passes the check, a grant
/// of another vault does not, a roster with only a self-enrolled first device
/// pins nothing, and a malformed roster is an error rather than "no pin".
#[cfg(unix)]
#[test]
fn a_keyless_vaults_roster_pins_the_grant_to_its_identity() {
    let log = TestLog::new("roster-pin");
    let dir_a = tempfile::tempdir().unwrap();
    let mut a = Vault::open(dir_a.path().join("credentials"));
    a.create_first_device(PASS_A, "device-a").unwrap();

    // Only the first device: nothing an identity signed.
    let dir_b = tempfile::tempdir().unwrap();
    let (credentials, _) = vault_with_a_dangling_key(&a, dir_b.path());
    let b = Vault::open(&credentials);
    assert!(b.umk_is_dangling_symlink());
    assert!(
        b.held_vault_signed_devices().unwrap().is_empty(),
        "{}",
        log.context()
    );

    // A invites a device: its roster now vouches for A's identity.
    let _ = grant_from(&mut a);
    let dir_c = tempfile::tempdir().unwrap();
    let (credentials, _) = vault_with_a_dangling_key(&a, dir_c.path());
    let c = Vault::open(&credentials);
    let signed = c.held_vault_signed_devices().unwrap();
    log.record(format!("{} signed device(s)", signed.len()));
    assert_eq!(signed.len(), 1, "{}", log.context());

    let (_, grant_a) = grant_from(&mut a);
    assert!(ah_vault::identity_signed_all(
        &grant_a.upload.identity_ed25519_public,
        &signed
    ));
    let dir_other = tempfile::tempdir().unwrap();
    let mut other = Vault::open(dir_other.path().join("credentials"));
    other.create_first_device("another-vault-passphrase", "other").unwrap();
    let (_, grant_other) = grant_from(&mut other);
    assert!(!ah_vault::identity_signed_all(
        &grant_other.upload.identity_ed25519_public,
        &signed
    ));
    assert!(
        !ah_vault::identity_signed_all(&grant_a.upload.identity_ed25519_public, &[]),
        "an empty roster pin proves nothing"
    );

    // A malformed roster is not evidence either way.
    std::fs::write(c.paths().devices_file(), b"{ not a roster").unwrap();
    assert!(c.held_vault_signed_devices().is_err());
}

/// A host whose `umk.json` is a dangling symlink (the rest of a vault of
/// A's still on it) joins A's vault: the link and the other membership files
/// are moved aside together, as the link (never followed: its target is not
/// created), the objects stay and open under the joined vault, and the host
/// is a device that its own passphrase opens.
#[cfg(unix)]
#[test]
fn a_vault_with_a_dangling_key_is_moved_aside_and_joined() {
    let log = TestLog::new("dangling-join");
    let dir_a = tempfile::tempdir().unwrap();
    let mut a = Vault::open(dir_a.path().join("credentials"));
    a.create_first_device(PASS_A, "device-a").unwrap();
    a.seal_registry_credential("work", "claude", br#"{"token":"invented-secret-value"}"#)
        .unwrap();

    let dir_b = tempfile::tempdir().unwrap();
    let (credentials, target) = vault_with_a_dangling_key(&a, dir_b.path());
    let mut b = Vault::open(&credentials);
    assert!(b.umk_is_dangling_symlink() && b.is_device() && !b.is_initialized());

    let (generated, grant) = grant_from(&mut a);
    let moved = b
        .join_with_grant_moving_aside(generated, &grant, PASS_B)
        .unwrap()
        .expect("the keyless vault was moved aside");
    log.record(format!("moved aside to {}", moved.display()));
    let moved_link = moved.join("umk.json");
    assert!(
        std::fs::symlink_metadata(&moved_link).unwrap().file_type().is_symlink(),
        "the link itself was moved: {}",
        log.context()
    );
    assert_eq!(std::fs::read_link(&moved_link).unwrap(), target);
    assert!(
        std::fs::symlink_metadata(&target).is_err(),
        "the link's target was never created"
    );
    assert!(
        !target.parent().unwrap().exists(),
        "nor its directory: {}",
        log.context()
    );
    for name in ["this-device.json", "devices.json"] {
        assert!(
            moved.join(name).is_file(),
            "{name} moved: {}",
            log.context()
        );
    }
    assert!(b.opens_as_this_device(PASS_B).unwrap());
    b.lock();
    b.unlock(PASS_B).unwrap();
    let sealed = b.read_sealed_object(&object_id("work", "claude")).unwrap().unwrap();
    assert!(contains(
        &b.open_sealed_object(&sealed).unwrap(),
        b"invented-secret-value"
    ));
}

/// A pending enrollment written before the roster pin existed reads with an
/// empty one, and one with the pin keeps it across a save and a read.
#[test]
fn a_pending_enrollments_roster_pin_round_trips() {
    let log = TestLog::new("roster-pin-round-trip");
    let generated = generate_device();
    let request = new_enrollment_request(&generated, "device-b");
    let mut pending = ah_vault::PendingDeviceEnrollment::seal(
        &generated,
        &request,
        "https://hub.example",
        None,
        0,
        PASS_B,
    )
    .unwrap();
    let old = serde_json::to_value(&pending).unwrap();
    assert!(
        old.get("expect_vault_signed_devices").is_none(),
        "an empty pin is not written: {old}"
    );
    let read: ah_vault::PendingDeviceEnrollment = serde_json::from_value(old).unwrap();
    assert!(
        read.expect_vault_signed_devices.is_empty(),
        "{}",
        log.context()
    );

    let dir_a = tempfile::tempdir().unwrap();
    let mut a = Vault::open(dir_a.path().join("credentials"));
    a.create_first_device(PASS_A, "device-a").unwrap();
    let _ = grant_from(&mut a);
    pending.expect_vault_signed_devices = a.read_devices().unwrap().invited_device_keys();
    assert_eq!(pending.expect_vault_signed_devices.len(), 1);
    let dir_b = tempfile::tempdir().unwrap();
    let b = Vault::open(dir_b.path().join("credentials"));
    b.save_pending_enrollment(&pending).unwrap();
    let saved = b.pending_enrollment().unwrap().unwrap();
    log.record(format!(
        "saved pin: {:?}",
        saved.expect_vault_signed_devices
    ));
    assert_eq!(
        saved.expect_vault_signed_devices,
        pending.expect_vault_signed_devices,
        "{}",
        log.context()
    );
}
