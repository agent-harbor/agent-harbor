// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The answers a person gives to an install that would not continue the
//! installed Extension (`InstallApprovals`), and the typed questions
//! (`InstallApprovalNeeded`) a caller puts to them: a publisher change is
//! approved for one exact key, and a downgrade only when asked for.

#[path = "support/continuity.rs"]
mod continuity;
mod support;

use std::io::Write as _;

use ah_extensions::manage::{
    ExtensionsScope, InstallApprovalNeeded, InstallApprovals, TrustPolicy, UnsignedDisposition,
    add_extra, install_extra, install_extra_with,
};
use ah_extensions::{PublisherIdentity, key_fingerprint};
use continuity::{World, strict, write_extension};
use support::logged;

fn fingerprint(publisher: &PublisherIdentity) -> String {
    key_fingerprint(&publisher.designation().ed25519_public).unwrap()
}

fn install_with(
    world: &World,
    spec: &str,
    market: &str,
    approvals: &InstallApprovals,
) -> anyhow::Result<()> {
    install_extra_with(
        &world.cfg,
        spec,
        None,
        ExtensionsScope::User,
        Some(&world.market(market)),
        &strict(),
        approvals,
    )
    .map(drop)
}

fn approval_needed(error: &anyhow::Error) -> InstallApprovalNeeded {
    error
        .downcast_ref::<InstallApprovalNeeded>()
        .unwrap_or_else(|| panic!("expected a question for a person, got: {error:#}"))
        .clone()
}

#[test]
fn a_publisher_change_is_approved_for_one_exact_key() {
    logged("publisher-change-approval", |log| {
        let tmp = tempfile::tempdir()?;
        let world = World::new(tmp.path());
        world.publish("a", "ci", "1.0.0", &world.acme)?;
        world.install("ci", "a")?;
        world.publish("b", "ci", "2.0.0", &world.mallory)?;

        let expected = InstallApprovalNeeded::NeedsPublisherChangeApproval {
            name: "ci".to_string(),
            old_publisher: Some("acme".to_string()),
            old_fingerprint: Some(fingerprint(&world.acme)),
            new_publisher: "mallory".to_string(),
            new_fingerprint: fingerprint(&world.mallory),
        };
        let unapproved = install_with(&world, "ci", "b", &InstallApprovals::default())
            .expect_err("a publisher change needs a person's approval");
        writeln!(log, "unapproved: {unapproved:#}")?;
        assert_eq!(approval_needed(&unapproved), expected);

        // An approval of another key approves nothing.
        let wrong_key = InstallApprovals {
            publisher_change: Some(fingerprint(&world.acme)),
            ..InstallApprovals::default()
        };
        let error = install_with(&world, "ci", "b", &wrong_key)
            .expect_err("an approval names the exact new key");
        assert_eq!(approval_needed(&error), expected);
        assert_eq!(world.installed("ci").0.as_deref(), Some("acme"));

        let approved = InstallApprovals {
            publisher_change: Some(fingerprint(&world.mallory)),
            ..InstallApprovals::default()
        };
        install_with(&world, "ci", "b", &approved)?;
        assert_eq!(
            world.installed("ci"),
            (Some("mallory".to_string()), Some("2.0.0".to_string()))
        );
        Ok(())
    });
}

#[test]
fn a_downgrade_installs_only_when_asked_for() {
    logged("downgrade-approval", |log| {
        let tmp = tempfile::tempdir()?;
        let world = World::new(tmp.path());
        world.publish("a", "ci", "9.0.0", &world.acme)?;
        world.publish("a", "ci", "10.0.0", &world.acme)?;
        world.install("ci", "a")?;

        let error = install_with(&world, "ci@9.0.0", "a", &InstallApprovals::default())
            .expect_err("a downgrade needs a person's approval");
        writeln!(log, "downgrade: {error:#}")?;
        assert_eq!(
            approval_needed(&error),
            InstallApprovalNeeded::NeedsDowngradeApproval {
                name: "ci".to_string(),
                installed: Some("10.0.0".to_string()),
                candidate: "9.0.0".to_string(),
            }
        );
        let allow = InstallApprovals {
            allow_downgrade: true,
            ..InstallApprovals::default()
        };
        install_with(&world, "ci@9.0.0", "a", &allow)?;
        assert_eq!(world.installed("ci").1.as_deref(), Some("9.0.0"));
        Ok(())
    });
}

#[test]
fn a_local_install_is_not_replaced_silently() {
    logged("local-install-not-replaced", |log| {
        let tmp = tempfile::tempdir()?;
        let world = World::new(tmp.path());
        let local = tmp.path().join("local-ci");
        write_extension(&local, "ci", "0.1.0");
        add_extra(
            &world.cfg,
            "ci",
            Some(&local),
            ExtensionsScope::User,
            &TrustPolicy {
                unsigned: UnsignedDisposition::Allow,
                require_signature: false,
            },
        )?;
        world.publish("a", "ci", "1.0.0", &world.acme)?;
        let error = install_with(&world, "ci", "a", &InstallApprovals::default())
            .expect_err("a registry install does not silently replace a local one");
        writeln!(log, "local: {error:#}")?;
        assert_eq!(
            approval_needed(&error),
            InstallApprovalNeeded::NeedsPublisherChangeApproval {
                name: "ci".to_string(),
                old_publisher: None,
                old_fingerprint: None,
                new_publisher: "acme".to_string(),
                new_fingerprint: fingerprint(&world.acme),
            }
        );
        Ok(())
    });
}

/// #419, the other direction: a local, unsigned `--from` tree does not
/// silently replace an install a publisher signed (even where the policy lets
/// unsigned sources in); it installs when the person approves dropping the
/// signed copy.
#[test]
fn a_signed_install_is_not_replaced_by_a_local_tree_silently() {
    logged("signed-install-not-replaced-by-local", |log| {
        let tmp = tempfile::tempdir()?;
        let world = World::new(tmp.path());
        world.publish("a", "ci", "1.0.0", &world.acme)?;
        world.install("ci", "a")?;
        let local = tmp.path().join("local-ci");
        write_extension(&local, "ci", "2.0.0");
        let allow = TrustPolicy {
            unsigned: UnsignedDisposition::Allow,
            require_signature: false,
        };
        let error = install_extra(
            &world.cfg,
            "ci",
            Some(&local),
            ExtensionsScope::User,
            None,
            &allow,
        )
        .expect_err("an unsigned tree does not silently replace a signed install");
        writeln!(log, "local over signed: {error:#}")?;
        assert_eq!(
            approval_needed(&error),
            InstallApprovalNeeded::NeedsUnsignedReplacementApproval {
                name: "ci".to_string(),
                old_publisher: Some("acme".to_string()),
                old_fingerprint: Some(fingerprint(&world.acme)),
            }
        );
        assert_eq!(
            world.installed("ci"),
            (Some("acme".to_string()), Some("1.0.0".to_string()))
        );

        let approved = InstallApprovals {
            unsigned_replacement: true,
            ..InstallApprovals::default()
        };
        install_extra_with(
            &world.cfg,
            "ci",
            Some(&local),
            ExtensionsScope::User,
            None,
            &allow,
            &approved,
        )?;
        assert_eq!(
            world.installed("ci").0,
            None,
            "the local copy records no publisher"
        );
        let dir = ah_extensions::manage::store_dir_for("ci").expect("ci is installed");
        assert_eq!(
            ah_extensions::load_extension(&dir)?.version_identity().version,
            "2.0.0"
        );
        Ok(())
    });
}
