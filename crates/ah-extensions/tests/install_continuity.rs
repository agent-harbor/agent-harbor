// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An install from a registry over an installed Extension must continue it
//! (`specs/Extensions.md` § "Install continuity and release order"):
//!
//! - another publisher's artifact does not replace the installed one, and
//!   neither does the same account signing with another key;
//! - the latest version is the highest SemVer release (`10.0.0` after
//!   `9.0.0`), and an older release does not replace a newer one;
//! - in a registry, the first publisher of a name owns it: another publisher
//!   can neither publish under it nor have an artifact under it verify.
//!
//! Every publisher here is pinned in the configured trust root, so a refusal
//! is never the trust policy's. These tests use only the install API that
//! predates the continuity checks, so they fail against a tree without them;
//! the approvals that let a person override a refusal are tested in
//! `install_approvals.rs`.

#[path = "support/continuity.rs"]
mod continuity;
mod support;

use std::io::Write as _;

use ah_extensions::manage::{ExtensionsScope, TrustPolicy, install_extra};
use ah_extensions::{PublisherIdentity, Registry, key_fingerprint};
use continuity::World;
use support::logged;

#[test]
fn install_refuses_a_publisher_swap() {
    logged("install-refuses-publisher-swap", |log| {
        let tmp = tempfile::tempdir()?;
        let world = World::new(tmp.path());
        world.publish("a", "ci", "1.0.0", &world.acme)?;
        world.install("ci", "a")?;

        // Another (trusted) publisher's later release of the same name, from
        // another registry, does not replace the installed copy.
        world.publish("b", "ci", "2.0.0", &world.mallory)?;
        let error = world.install("ci", "b").expect_err("a publisher swap is refused");
        writeln!(log, "swap: {error:#}")?;
        let mallory = key_fingerprint(&world.mallory.designation().ed25519_public)?;
        assert!(
            error.to_string().contains(&mallory),
            "the refusal names the new key to check: {error:#}"
        );
        assert_eq!(
            world.installed("ci"),
            (Some("acme".to_string()), Some("1.0.0".to_string())),
            "the installed copy is untouched"
        );
        Ok(())
    });
}

#[test]
fn install_refuses_the_same_account_under_another_key() {
    logged("install-refuses-rekey", |log| {
        let tmp = tempfile::tempdir()?;
        let world = World::new(tmp.path());
        // An unpinned account, installed under the default `warn` policy.
        let first = PublisherIdentity::from_seed("drifter", [61; 32]);
        let rekeyed = PublisherIdentity::from_seed("drifter", [62; 32]);
        world.publish("a", "tools", "1.0.0", &first)?;
        let install = |market: &str| {
            install_extra(
                &world.cfg,
                "tools",
                None,
                ExtensionsScope::User,
                Some(&world.market(market)),
                &TrustPolicy::default(),
            )
        };
        install("a")?;
        world.publish("b", "tools", "2.0.0", &rekeyed)?;
        let error = install("b").expect_err("the same account under another key is refused");
        writeln!(log, "rekey: {error:#}")?;
        assert!(
            error
                .to_string()
                .contains(&key_fingerprint(&rekeyed.designation().ed25519_public)?),
            "the refusal names the new key: {error:#}"
        );
        assert_eq!(
            world.installed("tools"),
            (Some("drifter".to_string()), Some("1.0.0".to_string()))
        );
        Ok(())
    });
}

#[test]
fn latest_release_is_the_highest_semver_version() {
    logged("latest-release-semver", |log| {
        let tmp = tempfile::tempdir()?;
        let world = World::new(tmp.path());
        world.publish("a", "ci", "9.0.0", &world.acme)?;
        world.publish("a", "ci", "10.0.0", &world.acme)?;
        world.publish("a", "ci", "10.0.0-rc.1", &world.acme)?;
        let registry = Registry::new(world.market("a"));
        let versions = registry.versions("ci");
        writeln!(log, "versions: {versions:?}")?;
        assert_eq!(versions, ["9.0.0", "10.0.0-rc.1", "10.0.0"]);
        assert_eq!(registry.resolve_version("ci", None)?, "10.0.0");
        world.install("ci", "a")?;
        assert_eq!(
            world.installed("ci"),
            (Some("acme".to_string()), Some("10.0.0".to_string()))
        );
        Ok(())
    });
}

#[test]
fn install_refuses_a_downgrade() {
    logged("install-refuses-downgrade", |log| {
        let tmp = tempfile::tempdir()?;
        let world = World::new(tmp.path());
        world.publish("a", "ci", "9.0.0", &world.acme)?;
        world.publish("a", "ci", "10.0.0", &world.acme)?;
        world.install("ci", "a")?;
        let error = world
            .install("ci@9.0.0", "a")
            .expect_err("an older release does not replace a newer one");
        writeln!(log, "downgrade: {error:#}")?;
        assert!(error.to_string().contains("9.0.0") && error.to_string().contains("10.0.0"));
        assert_eq!(
            world.installed("ci"),
            (Some("acme".to_string()), Some("10.0.0".to_string()))
        );
        // Reinstalling the installed release is not a downgrade.
        world.install("ci@10.0.0", "a")?;
        Ok(())
    });
}

#[test]
fn a_second_publisher_cannot_claim_an_owned_name() {
    logged("second-publisher-cannot-claim-name", |log| {
        let tmp = tempfile::tempdir()?;
        let world = World::new(tmp.path());
        world.publish("shared", "ci", "1.0.0", &world.acme)?;

        // At publish: the name belongs to its first publisher.
        let error = world
            .publish("shared", "ci", "2.0.0", &world.mallory)
            .expect_err("another publisher cannot publish an owned name");
        writeln!(log, "publish: {error:#}")?;
        assert!(error.to_string().contains("acme"), "{error:#}");
        let shared = world.market("shared");
        assert!(!shared.join("ci/2.0.0").exists(), "nothing is reserved");
        assert_eq!(Registry::new(&shared).versions("ci"), ["1.0.0"]);

        // At verify: an artifact another publisher signed, placed under the
        // owned name by other means (a copy, a sync), does not verify.
        world.publish("own", "ci", "2.0.0", &world.mallory)?;
        copy_tree(
            &world.market("own").join("ci/2.0.0"),
            &shared.join("ci/2.0.0"),
        )?;
        offer_key(&shared, &world.mallory)?;
        let error = Registry::new(&shared)
            .verify("ci", "2.0.0")
            .expect_err("an artifact under another publisher's name does not verify");
        writeln!(log, "verify: {error:#}")?;
        assert!(error.to_string().contains("acme"), "{error:#}");
        Ok(())
    });
}

#[test]
fn a_registry_without_name_owners_gives_the_name_to_its_publisher() {
    logged("legacy-registry-name-owner", |log| {
        let tmp = tempfile::tempdir()?;
        let world = World::new(tmp.path());
        world.publish("legacy", "ci", "1.0.0", &world.acme)?;
        // A registry written before names had owners records none.
        let legacy = world.market("legacy");
        let publishers = legacy.join("publishers.toml");
        let mut document: toml::Table = toml::from_str(&std::fs::read_to_string(&publishers)?)?;
        document.remove("names");
        std::fs::write(&publishers, toml::to_string(&document)?)?;

        let error = world
            .publish("legacy", "ci", "2.0.0", &world.mallory)
            .expect_err("the publisher of the existing versions owns the name");
        writeln!(log, "legacy: {error:#}")?;
        assert!(error.to_string().contains("acme"), "{error:#}");
        world.publish("legacy", "ci", "2.0.0", &world.acme)?;
        Ok(())
    });
}

#[test]
fn racing_publishers_cannot_both_own_a_new_name() {
    logged("racing-publishers-one-owner", |log| {
        let tmp = tempfile::tempdir()?;
        let market = tmp.path().join("market");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let threads: Vec<_> = (1..=8u8)
            .map(|seed| {
                let source = tmp.path().join(format!("source-{seed}"));
                continuity::write_extension(&source, "race", &format!("1.0.{seed}"));
                let (market, barrier) = (market.clone(), barrier.clone());
                std::thread::spawn(move || {
                    let extension = ah_extensions::load_extension(&source).unwrap();
                    let publisher =
                        PublisherIdentity::from_seed(format!("racer-{seed}"), [seed; 32]);
                    barrier.wait();
                    Registry::new(market)
                        .publish(&extension, &source, &publisher)
                        .map(|published| published.identity.version)
                        .map_err(|error| format!("{error:#}"))
                })
            })
            .collect();
        let outcomes: Vec<_> = threads.into_iter().map(|thread| thread.join().unwrap()).collect();
        writeln!(log, "outcomes: {outcomes:?}")?;
        let winners: Vec<&String> =
            outcomes.iter().filter_map(|outcome| outcome.as_ref().ok()).collect();
        assert_eq!(
            winners.len(),
            1,
            "exactly one publisher owns the name: {outcomes:?}"
        );
        for error in outcomes.iter().filter_map(|outcome| outcome.as_ref().err()) {
            assert!(error.contains("belongs to publisher"), "{error}");
        }
        assert_eq!(
            Registry::new(&market).versions("race"),
            [winners[0].clone()]
        );
        Ok(())
    });
}

/// Copy a published artifact directory (regular files and directories only).
fn copy_tree(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Make registry `market` offer `publisher`'s key, as its `publishers.toml`
/// would after that publisher published anything there.
fn offer_key(
    market: &std::path::Path,
    publisher: &PublisherIdentity,
) -> Result<(), Box<dyn std::error::Error>> {
    let path = market.join("publishers.toml");
    let mut document: toml::Table = toml::from_str(&std::fs::read_to_string(&path)?)?;
    let designation = publisher.designation();
    let mut entry = toml::Table::new();
    entry.insert("publisher_id".into(), designation.publisher_id.into());
    entry.insert("ed25519_public".into(), designation.ed25519_public.into());
    document
        .entry("publishers")
        .or_insert(toml::Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or("publishers is not an array")?
        .push(toml::Value::Table(entry));
    std::fs::write(&path, toml::to_string(&document)?)?;
    Ok(())
}
