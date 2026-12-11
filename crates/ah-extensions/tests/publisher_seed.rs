// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The publisher seed (`publisher.seed`) is a publisher's private signing
//! key: `PublisherIdentity::load_or_create` writes it readable and writable by
//! its owner only, and refuses one its group or others can access.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt as _;

use ah_extensions::PublisherIdentity;

#[test]
fn publisher_seed_is_written_private_to_its_owner() {
    let tmp = tempfile::tempdir().unwrap();
    let first = PublisherIdentity::load_or_create(tmp.path(), "acme").unwrap();
    let mode = std::fs::metadata(tmp.path().join("publisher.seed"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(
        mode & 0o777,
        0o600,
        "the seed is written 0600 (mode {mode:o})"
    );
    let again = PublisherIdentity::load_or_create(tmp.path(), "acme").unwrap();
    assert_eq!(
        again.designation(),
        first.designation(),
        "the same key is loaded back"
    );
}

#[test]
fn publisher_seed_its_group_or_others_can_access_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    PublisherIdentity::load_or_create(tmp.path(), "acme").unwrap();
    let seed = tmp.path().join("publisher.seed");
    for mode in [0o640, 0o604, 0o644, 0o620] {
        std::fs::set_permissions(&seed, std::fs::Permissions::from_mode(mode)).unwrap();
        let error = PublisherIdentity::load_or_create(tmp.path(), "acme")
            .err()
            .unwrap_or_else(|| panic!("a seed with mode {mode:o} is refused"));
        assert!(
            format!("{error:#}").contains("accessible to its group or others"),
            "mode {mode:o}: {error:#}"
        );
    }
}
