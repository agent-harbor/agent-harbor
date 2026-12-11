// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `<name>.tmp` an older `ah` wrote through: a vault write leaves a young
//! one alone, since such a build may be writing through it now, and removes
//! one older than ten minutes, but only a regular file.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use ah_vault::Vault;

const PASSPHRASE: &str = "legacy-temp-test-passphrase";

fn log_file(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("ah-vault-legacy-temp-tests");
    std::fs::create_dir_all(&dir).expect("log dir");
    dir.join(format!("{test}-{}.log", std::process::id()))
}

fn age(path: &std::path::Path, by: Duration) {
    // A read-only handle is enough for the owner to set the times, and opens
    // a directory as well as a file.
    std::fs::File::open(path)
        .expect("open")
        .set_modified(SystemTime::now() - by)
        .expect("set mtime");
}

#[test]
fn only_a_stale_legacy_temp_file_is_tidied_away() {
    let log = log_file("only_a_stale_legacy_temp_file_is_tidied_away");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut vault = Vault::open(dir.path().join("credentials"));
    vault.create(PASSPHRASE).expect("create");
    // Sealing writes the sync ledger, `sync-state.toml`, beside its legacy
    // temporary name `sync-state.tmp`.
    let legacy = vault.paths().vault_dir().join("sync-state.tmp");

    std::fs::write(&legacy, b"an older build is writing").expect("legacy temp");
    age(&legacy, Duration::from_secs(9 * 60));
    vault.seal_registry_credential("work", "codex", b"{}").expect("seal");
    assert!(legacy.is_file(), "a young legacy temp file is left alone");

    age(&legacy, Duration::from_secs(11 * 60));
    vault.seal_registry_credential("work", "claude", b"{}").expect("seal");
    assert!(!legacy.exists(), "a stale one is removed");

    std::fs::create_dir(&legacy).expect("directory of that name");
    age(&legacy, Duration::from_secs(11 * 60));
    vault.seal_registry_credential("work", "gemini", b"{}").expect("seal");
    assert!(legacy.is_dir(), "only a regular file is removed");
    std::fs::write(&log, "kept the young file, removed the stale one\n").expect("log");
}
