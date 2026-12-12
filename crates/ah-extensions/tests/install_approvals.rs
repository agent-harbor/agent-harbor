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
    add_extra, install_extra, install_extra_with, remove_extra,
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

/// SEC-419, the other direction: a local, unsigned `--from` tree does not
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

/// The policy that lets a local, unsigned tree in, so the continuity rule is
/// what decides.
fn allow_unsigned() -> TrustPolicy {
    TrustPolicy {
        unsigned: UnsignedDisposition::Allow,
        require_signature: false,
    }
}

/// The version of the tree installed for `name`, as its manifest declares it.
fn installed_version(name: &str) -> String {
    let dir = ah_extensions::manage::store_dir_for(name).expect("installed");
    ah_extensions::load_extension(&dir)
        .expect("the installed tree loads")
        .version_identity()
        .version
}

/// SEC-635 on `install --from`: a local tree, like any release, does not move the
/// installed Extension backwards unless the person approves the downgrade.
#[test]
fn a_local_tree_does_not_downgrade_the_installed_extension_silently() {
    logged("local-tree-downgrade", |log| {
        let tmp = tempfile::tempdir()?;
        let world = World::new(tmp.path());
        let newer = tmp.path().join("ci-2");
        write_extension(&newer, "ci", "2.0.0");
        let older = tmp.path().join("ci-1");
        write_extension(&older, "ci", "1.0.0");
        let install_from = |from: &std::path::Path, approvals: &InstallApprovals| {
            install_extra_with(
                &world.cfg,
                "ci",
                Some(from),
                ExtensionsScope::User,
                None,
                &allow_unsigned(),
                approvals,
            )
            .map(drop)
        };
        install_from(&newer, &InstallApprovals::default())?;

        let error = install_from(&older, &InstallApprovals::default())
            .expect_err("an earlier local tree needs a person's approval");
        writeln!(log, "downgrade: {error:#}")?;
        assert_eq!(
            approval_needed(&error),
            InstallApprovalNeeded::NeedsDowngradeApproval {
                name: "ci".to_string(),
                installed: Some("2.0.0".to_string()),
                candidate: "1.0.0".to_string(),
            }
        );
        assert_eq!(installed_version("ci"), "2.0.0", "nothing was installed");

        install_from(&newer, &InstallApprovals::default())?;
        install_from(
            &older,
            &InstallApprovals {
                allow_downgrade: true,
                ..InstallApprovals::default()
            },
        )?;
        assert_eq!(installed_version("ci"), "1.0.0");
        Ok(())
    });
}

/// SEC-635 on `add --from`, the path `POST /api/v1/extensions` takes: it neither
/// replaces a signed install with an unsigned tree nor moves the installed
/// Extension backwards. It asks no one, so both are refused, naming what a
/// person would approve through `install --from`; re-adding the installed
/// version, and a later one, still works.
#[test]
fn adding_a_local_tree_is_held_to_the_installed_extension() {
    logged("add-from-continuity", |log| {
        let tmp = tempfile::tempdir()?;
        let world = World::new(tmp.path());
        world.publish("a", "ci", "1.0.0", &world.acme)?;
        world.install("ci", "a")?;
        let local = tmp.path().join("local-ci");
        write_extension(&local, "ci", "2.0.0");
        let add = |name: &str, from: &std::path::Path| {
            add_extra(
                &world.cfg,
                name,
                Some(from),
                ExtensionsScope::User,
                &allow_unsigned(),
            )
            .map(drop)
        };

        let error = add("ci", &local).expect_err("an unsigned tree does not replace a signed one");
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
            (Some("acme".to_string()), Some("1.0.0".to_string())),
            "the signed install is untouched"
        );

        let lint_2 = tmp.path().join("lint-2");
        write_extension(&lint_2, "lint", "2.0.0");
        let lint_1 = tmp.path().join("lint-1");
        write_extension(&lint_1, "lint", "1.0.0");
        add("lint", &lint_2)?;
        let error = add("lint", &lint_1).expect_err("an earlier tree does not replace a later one");
        writeln!(log, "downgrade: {error:#}")?;
        assert_eq!(
            approval_needed(&error),
            InstallApprovalNeeded::NeedsDowngradeApproval {
                name: "lint".to_string(),
                installed: Some("2.0.0".to_string()),
                candidate: "1.0.0".to_string(),
            }
        );
        assert_eq!(installed_version("lint"), "2.0.0", "nothing was installed");
        add("lint", &lint_2)?;
        let lint_3 = tmp.path().join("lint-3");
        write_extension(&lint_3, "lint", "3.0.0-rc.1");
        add("lint", &lint_3)?;
        assert_eq!(installed_version("lint"), "3.0.0-rc.1");
        Ok(())
    });
}

/// SemVer precedence on a registry install: a release candidate continues to
/// its release, which is the latest version.
#[test]
fn a_registry_install_moves_a_release_candidate_to_its_release() {
    logged("registry-candidate-to-release", |log| {
        let tmp = tempfile::tempdir()?;
        let world = World::new(tmp.path());
        world.publish("a", "ci", "1.0.0-rc.1", &world.acme)?;
        world.install("ci", "a")?;
        world.publish("a", "ci", "1.0.0", &world.acme)?;
        world.install("ci", "a")?;
        writeln!(log, "installed: {:?}", world.installed("ci"))?;
        assert_eq!(
            world.installed("ci"),
            (Some("acme".to_string()), Some("1.0.0".to_string()))
        );
        Ok(())
    });
}

/// SEC-635: `add --from` and `remove --purge` are reached from requests
/// (`POST /api/v1/extensions`, `DELETE /api/v1/extensions/{name}?purge=true`).
/// A name that is not an Extension name (an absolute path, or one that climbs
/// out with `..`) is refused before anything is created for it: no lock file
/// lands, and no lock is held, outside the store's lock directory, and the
/// purge leaves the default set alone.
#[test]
fn a_crafted_name_creates_nothing_outside_the_store() {
    logged("crafted-name", |log| {
        let tmp = tempfile::tempdir()?;
        let world = World::new(tmp.path());
        let store = ah_extensions::extensions_store_root();
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside)?;
        let source = tmp.path().join("crafted-src");
        write_extension(&source, "ci", "1.0.0");
        let absolute = outside.join("victim");
        let crafted = [
            absolute.to_str().expect("utf-8 path").to_string(),
            "../escaped".to_string(),
            "../../escaped-further".to_string(),
        ];
        let config_before = std::fs::read(&world.cfg.user).ok();
        for name in &crafted {
            let error = add_extra(
                &world.cfg,
                name,
                Some(&source),
                ExtensionsScope::User,
                &allow_unsigned(),
            )
            .expect_err("a crafted name is not added");
            writeln!(log, "add {name}: {error:#}")?;
            assert!(
                format!("{error:#}").contains("is not an Extension name"),
                "{error:#}"
            );

            let error = remove_extra(&world.cfg, name, ExtensionsScope::User, true)
                .expect_err("a crafted name is not purged");
            writeln!(log, "remove --purge {name}: {error:#}")?;
            assert!(
                format!("{error:#}").contains("is not an Extension name"),
                "{error:#}"
            );
        }
        // Where each name's lock file would have landed: `<store>/.locks/`
        // joined with an absolute name is that name; `..` climbs out.
        for stray in [
            outside.join("victim.lock"),
            store.join("escaped.lock"),
            store.parent().expect("the store has a parent").join("escaped-further.lock"),
        ] {
            assert!(!stray.exists(), "{} was created", stray.display());
        }
        assert_eq!(
            std::fs::read_dir(&outside)?.count(),
            0,
            "nothing was created outside"
        );
        assert_eq!(
            std::fs::read(&world.cfg.user).ok(),
            config_before,
            "a refused purge leaves the default set alone"
        );
        Ok(())
    });
}
