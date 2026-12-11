// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The sync-state ledger's push rule (`ah_vault::object::SyncState`,
//! `specs/Platform-Login-and-Credential-Sync.md`): a copy is pushed while it
//! changed locally since the platform last confirmed it. A fresh or rewritten
//! copy has changed; a copy the platform confirmed at its current version has
//! not, until a local write bumps the version again.

use std::path::PathBuf;

use ah_vault::SyncState;

fn log_file(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("ah-vault-sync-ledger-tests");
    std::fs::create_dir_all(&dir).expect("log dir");
    dir.join(format!("{test}-{}.log", std::process::id()))
}

#[test]
fn a_copy_is_pushed_until_the_platform_confirms_its_version() {
    let log = log_file("a_copy_is_pushed_until_the_platform_confirms_its_version");
    let mut ledger = SyncState::default();

    // Never synced: changed.
    let fresh = ledger.record_write("acct_work_codex");
    assert_eq!(
        (fresh.version, fresh.epoch, fresh.synced_version),
        (1, 1, None)
    );
    assert!(fresh.changed_since_sync(), "a never-synced copy is pushed");

    // The platform stored it at version 1: in step, not pushed.
    ledger.mark_synced("acct_work_codex", 1);
    let synced = ledger.get("acct_work_codex").expect("recorded").clone();
    assert_eq!((synced.version, synced.synced_version), (1, Some(1)));
    assert!(
        !synced.changed_since_sync(),
        "a confirmed copy is not pushed"
    );

    // A local write bumps the version past the confirmed one: pushed again.
    let rewritten = ledger.record_write("acct_work_codex");
    assert_eq!((rewritten.version, rewritten.synced_version), (2, Some(1)));
    assert!(rewritten.changed_since_sync(), "a rewritten copy is pushed");

    // A version the platform set without confirming the copy is a change.
    ledger.set_version("acct_work_codex", 7);
    assert!(ledger.get("acct_work_codex").expect("recorded").changed_since_sync());

    std::fs::write(&log, format!("{ledger:?}\n")).expect("log");
}

#[test]
fn a_pulled_copy_of_an_unknown_object_is_in_step_with_the_platform() {
    let log = log_file("a_pulled_copy_of_an_unknown_object_is_in_step_with_the_platform");
    let mut ledger = SyncState::default();

    // A pull installs a copy this ledger never recorded, at the platform's version.
    ledger.mark_synced("svc_figma-pat_figma", 5);
    let pulled = ledger.get("svc_figma-pat_figma").expect("recorded by the pull").clone();
    assert_eq!(
        (pulled.version, pulled.epoch, pulled.synced_version),
        (5, 1, Some(5))
    );
    assert!(
        !pulled.changed_since_sync(),
        "a pulled copy is not pushed back"
    );

    // Other objects are untouched.
    assert!(ledger.get("acct_work_codex").is_none());

    std::fs::write(&log, format!("{ledger:?}\n")).expect("log");
}
