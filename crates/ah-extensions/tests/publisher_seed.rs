// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The publisher seed (`publisher.seed`) is a publisher's private signing
//! key: `PublisherIdentity::load_or_create` writes it readable and writable by
//! its owner only, and refuses one its group or others can access, one
//! another user owns, and a link in its place (resolving or dangling).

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

#[test]
fn publisher_seed_behind_a_link_is_refused_not_followed() {
    let tmp = tempfile::tempdir().unwrap();
    let genuine = tmp.path().join("genuine");
    PublisherIdentity::load_or_create(&genuine, "acme").unwrap();

    // A link to a real, private seed: refused, not read through.
    let linked = tmp.path().join("linked");
    std::fs::create_dir_all(&linked).unwrap();
    std::os::unix::fs::symlink(
        genuine.join("publisher.seed"),
        linked.join("publisher.seed"),
    )
    .unwrap();
    let error = PublisherIdentity::load_or_create(&linked, "acme")
        .err()
        .expect("a link to a seed is refused");
    assert!(
        format!("{error:#}").contains("refused, not followed"),
        "{error:#}"
    );

    // A dangling link: refused, and no seed is written through it.
    let dangling = tmp.path().join("dangling");
    std::fs::create_dir_all(&dangling).unwrap();
    let target = tmp.path().join("planted.seed");
    std::os::unix::fs::symlink(&target, dangling.join("publisher.seed")).unwrap();
    PublisherIdentity::load_or_create(&dangling, "acme")
        .err()
        .expect("a dangling link is refused");
    assert!(!target.exists(), "nothing is written through the link");
}

#[test]
fn publisher_seed_another_user_owns_is_refused() {
    if !nix::unistd::geteuid().is_root() {
        // Giving a file to another user needs root, so a non-root run cannot
        // set this case up; the check is the same comparison with the
        // effective uid either way.
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    PublisherIdentity::load_or_create(tmp.path(), "acme").unwrap();
    let seed = tmp.path().join("publisher.seed");
    std::os::unix::fs::chown(&seed, Some(4242), Some(4242)).unwrap();
    assert_eq!(
        std::fs::metadata(&seed).unwrap().permissions().mode() & 0o777,
        0o600,
        "still private by mode; only the owner differs"
    );
    let error = PublisherIdentity::load_or_create(tmp.path(), "acme")
        .err()
        .expect("a seed another user owns is refused");
    assert!(
        format!("{error:#}").contains("owned by uid 4242"),
        "{error:#}"
    );
}
