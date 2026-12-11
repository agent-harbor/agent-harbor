// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The in-memory unlock cache (`ah_vault::session`): a single slot with a
//! bounded TTL that slides forward on every use, and an explicit zeroizing
//! lock. A cache keeps the TTL it was built with, a vault opened with a TTL
//! stays unlocked while it is used within that TTL, and `lock` ends the
//! session at once.

use std::path::PathBuf;
use std::time::Duration;

use ah_vault::{SessionCache, Vault, VaultError};

const PASSPHRASE: &str = "session-cache-test-passphrase";

fn log_file(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("ah-vault-session-cache-tests");
    std::fs::create_dir_all(&dir).expect("log dir");
    dir.join(format!("{test}-{}.log", std::process::id()))
}

#[test]
fn a_cache_keeps_the_ttl_it_was_built_with() {
    let log = log_file("a_cache_keeps_the_ttl_it_was_built_with");
    for ttl in [
        Duration::from_millis(1),
        Duration::from_secs(90),
        Duration::from_secs(8 * 60 * 60),
    ] {
        let mut cache = SessionCache::with_ttl(ttl);
        assert_eq!(cache.ttl(), ttl);
        // A new cache holds no session.
        assert!(!cache.is_unlocked());
        assert!(cache.get().is_none());
    }
    // The default matches ah-credentials' 15-minute key cache.
    assert_eq!(SessionCache::new().ttl(), Duration::from_secs(15 * 60));
    std::fs::write(&log, "ttl kept\n").expect("log");
}

#[test]
fn a_session_used_within_its_ttl_stays_unlocked_until_locked() {
    let log = log_file("a_session_used_within_its_ttl_stays_unlocked_until_locked");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut vault = Vault::open_with_ttl(dir.path(), Duration::from_secs(60 * 60));
    vault.create(PASSPHRASE).expect("create leaves the session unlocked");
    assert!(vault.is_unlocked());

    // Each use slides the TTL forward; it never ends the session early.
    let id = vault
        .seal_registry_credential("work", "codex", br#"{"fake":"token"}"#)
        .expect("seal while unlocked");
    assert!(
        vault.is_unlocked(),
        "a use within the TTL keeps the session"
    );
    assert_eq!(
        vault.open_object(&id).expect("open"),
        br#"{"fake":"token"}"#
    );
    assert!(vault.is_unlocked(), "a second use keeps it too");
    assert_eq!(
        vault.open_object(&id).expect("open again"),
        br#"{"fake":"token"}"#
    );

    // An explicit lock ends it, and a locked vault refuses to open objects.
    vault.lock();
    assert!(!vault.is_unlocked());
    assert!(matches!(vault.open_object(&id), Err(VaultError::Locked)));

    // Unlocking again restores access.
    vault.unlock(PASSPHRASE).expect("unlock");
    assert!(vault.is_unlocked());
    assert_eq!(
        vault.open_object(&id).expect("open"),
        br#"{"fake":"token"}"#
    );
    std::fs::write(&log, "session slid and locked\n").expect("log");
}
