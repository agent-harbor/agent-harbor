// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A passphrase change as its caller drives it (CRED-AREQ12;
//! `specs/Credential-Automation.md` § The Vault Passphrase on a Device →
//! Changing the passphrase; `ah_vault::passphrase_change`): the change lock,
//! a regular file in `vault/` that is refused when anything else is there;
//! the recovery the caller runs under it, which finds nothing to do when there
//! is no journal; and what a change that fails before its commit tells its
//! caller: the failure, and whether the change was rolled back or the next
//! command that reads the store rolls it back. The message is what the CLI
//! shows the user, so it names the failure and never a content.

use std::path::PathBuf;

use ah_vault::passphrase_change::{JOURNAL_FILE, LOCK_FILE};
use ah_vault::{
    ChangeFailed, ChangeLock, ChangeStage, Recovery, StagedItem, VaultError, VaultPaths,
};
use zeroize::Zeroizing;

fn log_file(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("ah-vault-passphrase-change-commit-tests");
    std::fs::create_dir_all(&dir).expect("log dir");
    dir.join(format!("{test}-{}.log", std::process::id()))
}

#[test]
fn a_change_interrupted_before_its_commit_reports_the_rollback() {
    let log = log_file("a_change_interrupted_before_its_commit_reports_the_rollback");
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = VaultPaths::new(dir.path().join("credentials"));
    std::fs::create_dir_all(paths.vault_dir()).expect("vault dir");
    let item = paths.umk_file();
    std::fs::write(&item, b"old fake wrapping").expect("write the item");

    let lock = ChangeLock::try_acquire(&paths).expect("lock").expect("not held");
    let mut hook = |stage: ChangeStage| {
        if stage == ChangeStage::Staging {
            Err(std::io::Error::other("injected fault"))
        } else {
            Ok(())
        }
    };
    let failed = lock
        .commit(
            vec![StagedItem {
                path: item.clone(),
                contents: Zeroizing::new(b"new fake wrapping".to_vec()),
            }],
            &mut hook,
        )
        .expect_err("the injected fault fails the change");
    let message = failed.to_string();
    assert_eq!(
        message,
        "interrupted at stage staging: injected fault; the change was rolled back"
    );
    assert!(failed.rollback.is_ok());
    assert_eq!(
        std::fs::read(&item).expect("read the item"),
        b"old fake wrapping",
        "the item keeps its old content"
    );
    std::fs::write(&log, format!("{message}\n")).expect("log");
}

#[test]
fn a_failed_rollback_says_the_next_command_rolls_it_back() {
    let log = log_file("a_failed_rollback_says_the_next_command_rolls_it_back");
    let failed = ChangeFailed {
        error: "writing vault/umk.json.passphrase-new failed".to_string(),
        rollback: Err("renaming vault/umk.json.passphrase-old back failed".to_string()),
    };
    let message = failed.to_string();
    assert_eq!(
        message,
        "writing vault/umk.json.passphrase-new failed; rolling back failed too (renaming \
         vault/umk.json.passphrase-old back failed); the next command that reads the store \
         rolls it back"
    );
    std::fs::write(&log, format!("{message}\n")).expect("log");
}

/// The hook sees each stage once, in order, and each stage is the point its
/// documentation names: `Staging` with only the first item's new content
/// staged, `Renaming` with only the first item moved off its name.
#[test]
fn the_hook_sees_each_stage_once_at_the_documented_point() {
    let log = log_file("the_hook_sees_each_stage_once_at_the_documented_point");
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = VaultPaths::new(dir.path().join("credentials"));
    std::fs::create_dir_all(paths.vault_dir()).expect("vault dir");
    let items = [paths.umk_file(), paths.this_device_file()];
    for item in &items {
        std::fs::write(item, b"old fake wrapping").expect("write the item");
    }
    let suffixed = |path: &std::path::Path, suffix: &str| {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        PathBuf::from(name)
    };

    let mut seen = Vec::new();
    let mut hook = |stage: ChangeStage| -> std::io::Result<()> {
        let first_staged = suffixed(&items[0], ".passphrase-new").exists();
        let second_staged = suffixed(&items[1], ".passphrase-new").exists();
        let first_at_name = items[0].exists();
        let second_at_name = items[1].exists();
        seen.push((
            stage,
            first_staged,
            second_staged,
            first_at_name,
            second_at_name,
        ));
        Ok(())
    };
    let lock = ChangeLock::try_acquire(&paths).expect("lock").expect("not held");
    let committed = lock
        .commit(
            items
                .iter()
                .map(|path| StagedItem {
                    path: path.clone(),
                    contents: Zeroizing::new(b"new fake wrapping".to_vec()),
                })
                .collect(),
            &mut hook,
        )
        .expect("the change commits");
    assert!(committed.cleanup_warning.is_none());

    // (stage, first staged, second staged, first at its name, second at its name)
    assert_eq!(
        seen,
        vec![
            (ChangeStage::Prepared, false, false, true, true),
            (ChangeStage::Staging, true, false, true, true),
            (ChangeStage::Renaming, true, true, false, true),
            (ChangeStage::Committed, false, false, true, true),
        ]
    );
    for item in &items {
        assert_eq!(std::fs::read(item).expect("read"), b"new fake wrapping");
    }
    std::fs::write(&log, format!("{seen:?}\n")).expect("log");
}

/// A change refuses to start when it cannot tell whether an item has a
/// `.passphrase-old` file left from an earlier change, exactly as when one is
/// there: nothing is written, so there is nothing to roll back. Here the
/// check fails because the item's name leaves no room for the suffix (a file
/// name is at most 255 bytes on the usual Linux and macOS filesystems).
#[test]
fn a_change_that_cannot_check_for_a_leftover_writes_nothing() {
    let log = log_file("a_change_that_cannot_check_for_a_leftover_writes_nothing");
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = VaultPaths::new(dir.path().join("credentials"));
    std::fs::create_dir_all(paths.vault_dir()).expect("vault dir");
    let keys = paths.credentials_dir().join("keys");
    std::fs::create_dir_all(&keys).expect("keys dir");
    let item = keys.join("a".repeat(250));
    std::fs::write(&item, b"old fake wrapping").expect("write the item");

    let lock = ChangeLock::try_acquire(&paths).expect("lock").expect("not held");
    let mut no_hook = |_: ChangeStage| -> std::io::Result<()> { Ok(()) };
    let failed = lock
        .commit(
            vec![StagedItem {
                path: item.clone(),
                contents: Zeroizing::new(b"new fake wrapping".to_vec()),
            }],
            &mut no_hook,
        )
        .expect_err("the leftover check fails, so the change is refused");
    assert!(
        failed.rollback.is_ok(),
        "nothing was written, so nothing needed rolling back: {failed}"
    );
    assert!(
        !paths.vault_dir().join("passphrase-change.json").exists(),
        "no journal was written: {failed}"
    );
    assert_eq!(std::fs::read(&item).expect("read"), b"old fake wrapping");
    std::fs::write(&log, format!("{failed}\n")).expect("log");
}

/// The caller recovers right after it takes the lock, before it commits; with
/// no journal on disk (the usual case) the recovery finds nothing to do and
/// changes nothing.
#[test]
fn recovering_a_store_with_no_journal_finds_nothing() {
    let log = log_file("recovering_a_store_with_no_journal_finds_nothing");
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = VaultPaths::new(dir.path().join("credentials"));
    std::fs::create_dir_all(paths.vault_dir()).expect("vault dir");
    let item = paths.umk_file();
    std::fs::write(&item, b"old fake wrapping").expect("write the item");

    let lock = ChangeLock::try_acquire(&paths).expect("lock").expect("not held");
    let recovery = lock.recover().expect("no journal is nothing to recover");
    assert_eq!(recovery, Recovery::Nothing);
    assert_eq!(
        std::fs::read(&item).expect("read the item"),
        b"old fake wrapping",
        "the item is untouched"
    );
    assert!(!paths.vault_dir().join(JOURNAL_FILE).exists());
    std::fs::write(&log, format!("{recovery:?}\n")).expect("log");
}

/// The change lock is a regular file in `vault/`. A symlink in its place, to
/// a file outside the store or to nothing, is refused before anything is
/// opened through it, so taking the lock never writes or creates a file
/// elsewhere.
#[cfg(unix)]
#[test]
fn a_symlink_in_place_of_the_lock_file_is_refused() {
    let log = log_file("a_symlink_in_place_of_the_lock_file_is_refused");
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = VaultPaths::new(dir.path().join("credentials"));
    std::fs::create_dir_all(paths.vault_dir()).expect("vault dir");
    let lock_path = paths.vault_dir().join(LOCK_FILE);
    let refused = |what: &str| match ChangeLock::try_acquire(&paths) {
        Err(VaultError::Io { path, .. }) => assert_eq!(path, lock_path, "{what}"),
        other => panic!("{what} must be refused, got {other:?}"),
    };

    let outside = dir.path().join("outside.txt");
    std::fs::write(&outside, b"not the store's").expect("write the outside file");
    std::os::unix::fs::symlink(&outside, &lock_path).expect("symlink to a file");
    refused("a symlink to a file outside the store");
    assert_eq!(
        std::fs::read(&outside).expect("read the outside file"),
        b"not the store's"
    );

    std::fs::remove_file(&lock_path).expect("remove the symlink");
    let nowhere = dir.path().join("nowhere.lock");
    std::os::unix::fs::symlink(&nowhere, &lock_path).expect("dangling symlink");
    refused("a dangling symlink");
    assert!(!nowhere.exists(), "the symlink's target is not created");
    std::fs::write(&log, "symlinked lock files refused\n").expect("log");
}
