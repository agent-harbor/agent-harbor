// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The files that make a host's **membership** of a vault
//! (`VaultPaths::device_membership_files`): which of them count as a held
//! vault (`Vault::has_membership_files`), and that a join which fails after
//! moving them aside puts them back (`Self-Hosted-Fleet.md` §3.2.2: "A write
//! that fails after the move puts the moved files back").
//!
//! No mocks: real vault directories in temp dirs. The one injected fault is a
//! directory where the join writes its sync ledger, which makes that write
//! fail after the move, for any user (root included).

use std::path::{Path, PathBuf};

use ah_vault::{EnrollmentGrant, GeneratedDevice, Vault, generate_device, new_enrollment_request};

const PASS_A: &str = "membership-files-first-device-passphrase";
const PASS_B: &str = "membership-files-joining-device-passphrase";

fn log_file(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("ah-vault-membership-files-tests");
    std::fs::create_dir_all(&dir).expect("log dir");
    dir.join(format!("{test}-{}.log", std::process::id()))
}

/// A grant from `approver` for a fresh keypair, with that keypair.
fn grant_from(approver: &mut Vault) -> (GeneratedDevice, EnrollmentGrant) {
    let generated = generate_device();
    let request = new_enrollment_request(&generated, "device-b");
    let grant = approver
        .approve_enrollment_grant(&request, &request.computed_fingerprint())
        .expect("approve");
    (generated, grant)
}

/// The names of the entries of `dir`, sorted; empty when it does not exist.
fn entries(dir: &Path) -> Vec<String> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = read
        .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Each of the five device files alone makes a membership, a symlink (even a
/// dangling one) counts as present, and the vault's contents (objects, the
/// sync ledger, teams) are not a membership.
#[test]
fn each_device_file_alone_is_a_membership_and_the_vaults_contents_are_not() {
    let log = log_file("each_device_file_alone_is_a_membership");
    let dir = tempfile::tempdir().expect("tempdir");
    let vault = Vault::open(dir.path().join("credentials"));
    assert!(!vault.has_membership_files(), "a fresh host holds no vault");

    let vault_dir = vault.paths().vault_dir();
    std::fs::create_dir_all(vault.paths().objects_dir()).expect("objects dir");
    std::fs::create_dir_all(vault.paths().teams_dir().join("platform")).expect("teams dir");
    std::fs::write(vault.paths().sync_state_file(), "# fake ledger\n").expect("ledger");
    std::fs::write(
        vault.paths().objects_dir().join("cred_work_codex.json"),
        "{}",
    )
    .expect("object");
    assert!(
        !vault.has_membership_files(),
        "objects, the ledger and teams are the vault's contents"
    );

    let files = vault.paths().device_membership_files();
    let mut seen = String::new();
    for file in &files {
        assert!(file.starts_with(&vault_dir), "{}", file.display());
        std::fs::write(file, b"fake membership file").expect("write");
        seen.push_str(&format!("{}\n", file.display()));
        assert!(
            vault.has_membership_files(),
            "{} alone is a membership",
            file.display()
        );
        std::fs::remove_file(file).expect("remove");
        assert!(!vault.has_membership_files());
    }
    let names: Vec<_> = files
        .iter()
        .map(|file| file.file_name().expect("name").to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        [
            "umk.json",
            "this-device.json",
            "devices.json",
            "unlock.json",
            "recovery.json"
        ]
    );

    #[cfg(unix)]
    {
        let missing = dir.path().join("secrets-mount").join("umk.json");
        std::os::unix::fs::symlink(&missing, vault.paths().umk_file()).expect("symlink");
        assert!(
            vault.has_membership_files(),
            "a dangling link counts as present"
        );
    }
    std::fs::write(&log, seen).expect("log");
}

/// A host holds a whole copy of device A's vault. A join of that vault moves
/// the copy aside, and its ledger write then fails: the join reports the
/// error and the host is left as it was, byte for byte, with no backup
/// directory left behind and nothing of the failed join in place.
#[test]
fn a_join_that_fails_after_the_move_puts_the_held_vault_back() {
    let log = log_file("a_join_that_fails_after_the_move_puts_the_held_vault_back");
    let dir_a = tempfile::tempdir().expect("tempdir");
    let mut a = Vault::open(dir_a.path().join("credentials"));
    a.create_first_device(PASS_A, "device-a").expect("first device");

    let dir_b = tempfile::tempdir().expect("tempdir");
    let mut b = Vault::open(dir_b.path().join("credentials"));
    let b_vault = b.paths().vault_dir();
    std::fs::create_dir_all(&b_vault).expect("vault dir");
    let held = ["umk.json", "this-device.json", "devices.json"];
    let mut before = Vec::new();
    for name in held {
        std::fs::copy(a.paths().vault_dir().join(name), b_vault.join(name)).expect("copy");
        before.push(std::fs::read(b_vault.join(name)).expect("read"));
    }
    // The injected fault: the ledger path is a directory, so the join's
    // ledger write (after the move aside and the new `umk.json`) fails.
    std::fs::create_dir(b.paths().sync_state_file()).expect("fault");

    let (generated, grant) = grant_from(&mut a);
    let failed = b.join_with_grant_moving_aside(generated, &grant, PASS_B);
    let error = failed.expect_err("the ledger write fails");
    std::fs::write(&log, format!("join failed as injected: {error}\n")).expect("log");

    for (name, bytes) in held.iter().zip(&before) {
        let now = std::fs::read(b_vault.join(name))
            .unwrap_or_else(|e| panic!("{name} is back: {e}; log: {}", log.display()));
        assert_eq!(&now, bytes, "{name} is the held copy again");
    }
    for name in ["unlock.json", "recovery.json"] {
        assert!(
            std::fs::symlink_metadata(b_vault.join(name)).is_err(),
            "{name} was never there"
        );
    }
    assert!(
        entries(&b.paths().displaced_dir()).is_empty(),
        "no backup is left behind: {:?}",
        entries(&b.paths().displaced_dir())
    );
    assert!(b.is_device(), "the held device record is back");
    assert!(
        b.opens_as_this_device(PASS_A).expect("check"),
        "the held vault still opens under its own passphrase"
    );
    assert!(
        !b.opens_as_this_device(PASS_B).expect("check"),
        "the failed join made nothing of its own"
    );
}
