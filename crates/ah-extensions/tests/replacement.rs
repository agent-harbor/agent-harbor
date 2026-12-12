// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The continuity rule every install path shares
//! (`ah_extensions::replacement::continuity_breaks`) and the authority check a
//! management plane puts in front of it (`check_replacement`), on their own.
//! The tests that drive the rule through the real install, `--from`, `add`,
//! install-transaction and update paths are in `install_approvals.rs` and
//! `installed_update.rs`.

mod support;

use std::collections::BTreeMap;
use std::io::Write;

use ah_extensions::capability::{CapabilitySubject, PartType};
use ah_extensions::replacement::{
    ContinuityBreak, InstallScope, InstallerRole, ReleaseFacts, Replacement, ReplacementError,
    ReplacementRequest, check_replacement, continuity_breaks,
};
use ah_extensions::update_policy::{
    CheckStatus, ExtensionRevision, HardCheck, ReleaseRelation, UpdateBlocker, UpdatePolicies,
    UpdatePolicy, evaluate_update,
};
use support::logged;

const EXTENSION: &str = "corrections";
const ACME: &str = "acme";
const ACME_KEY: &str = "abababab";

/// A signed release of the Extension under test.
fn signed<'a>(publisher: &'a str, key: &'a str, version: &'a str) -> ReleaseFacts<'a> {
    ReleaseFacts {
        extension: EXTENSION,
        publisher: Some(publisher),
        publisher_key: Some(key),
        version: Some(version),
        content: None,
    }
}

/// An unsigned (local `--from`) release.
fn unsigned(version: &str) -> ReleaseFacts<'_> {
    ReleaseFacts {
        extension: EXTENSION,
        publisher: None,
        publisher_key: None,
        version: Some(version),
        content: None,
    }
}

fn with_content<'a>(facts: ReleaseFacts<'a>, content: &'a str) -> ReleaseFacts<'a> {
    ReleaseFacts {
        content: Some(content),
        ..facts
    }
}

fn breaks(installed: ReleaseFacts<'_>, incoming: ReleaseFacts<'_>) -> Vec<ContinuityBreak> {
    continuity_breaks(&installed, &incoming)
}

fn publisher_change(
    installed: (Option<&str>, Option<&str>),
    incoming: (Option<&str>, Option<&str>),
) -> ContinuityBreak {
    ContinuityBreak::PublisherChanged {
        installed_account: installed.0.map(str::to_string),
        installed_key: installed.1.map(str::to_string),
        incoming_account: incoming.0.map(str::to_string),
        incoming_key: incoming.1.map(str::to_string),
    }
}

/// A package-only revision snapshot, for the update comparator.
fn revision(publisher: &str, key: &str, version: &str, bytes: &str) -> ExtensionRevision {
    let identity = CapabilitySubject::new(
        EXTENSION,
        PartType::Payload,
        "package",
        publisher,
        key.repeat(32),
    )
    .expect("valid package subject");
    ExtensionRevision::new(identity, version, &bytes.repeat(64), &bytes.repeat(64), [])
        .expect("valid revision")
}

/// The writers allowed to write the Extension under test: a platform
/// administrator on a shared and on a tenant Extension, and a tenant's own
/// administrator on that tenant's Extension.
fn authorized() -> [(InstallerRole<'static>, InstallScope<'static>); 3] {
    [
        (InstallerRole::PlatformAdmin, InstallScope::Shared),
        (
            InstallerRole::PlatformAdmin,
            InstallScope::Tenant { tenant: "tenant-a" },
        ),
        (
            InstallerRole::TenantAdmin { tenant: "tenant-a" },
            InstallScope::Tenant { tenant: "tenant-a" },
        ),
    ]
}

fn check<'a>(
    role: InstallerRole<'a>,
    scope: InstallScope<'a>,
    installed: &'a [ReleaseFacts<'a>],
    incoming: ReleaseFacts<'a>,
) -> Result<Replacement, ReplacementError> {
    check_replacement(&ReplacementRequest {
        role,
        scope,
        installed,
        incoming,
    })
}

/// "Changing publisher identity always requires manual approval": another
/// account, another key, and a release whose signature status differs from
/// the installed copy's are each a publisher change. A key that differs only
/// in letter case is the same key.
#[test]
fn replacement_refuses_a_publisher_change() {
    logged("replacement-publisher-change", |log| {
        let installed = signed(ACME, ACME_KEY, "1.0.0");
        let cases = [
            (
                "another account",
                installed,
                signed("mallory", ACME_KEY, "2.0.0"),
                publisher_change(
                    (Some(ACME), Some(ACME_KEY)),
                    (Some("mallory"), Some(ACME_KEY)),
                ),
            ),
            (
                "another key",
                installed,
                signed(ACME, "cdcdcdcd", "2.0.0"),
                publisher_change((Some(ACME), Some(ACME_KEY)), (Some(ACME), Some("cdcdcdcd"))),
            ),
            (
                "an unsigned release over a signed install",
                installed,
                unsigned("2.0.0"),
                publisher_change((Some(ACME), Some(ACME_KEY)), (None, None)),
            ),
            (
                "a signed release over an unsigned install",
                unsigned("1.0.0"),
                signed(ACME, ACME_KEY, "2.0.0"),
                publisher_change((None, None), (Some(ACME), Some(ACME_KEY))),
            ),
            (
                "a signed release over a record that predates keys",
                ReleaseFacts {
                    publisher_key: None,
                    ..installed
                },
                signed(ACME, ACME_KEY, "2.0.0"),
                publisher_change((Some(ACME), None), (Some(ACME), Some(ACME_KEY))),
            ),
        ];
        for (case, before, after, expected) in cases {
            writeln!(log, "{case}")?;
            assert_eq!(breaks(before, after), vec![expected], "{case}");
        }
        assert_eq!(
            breaks(installed, signed(ACME, "ABABABAB", "2.0.0")),
            Vec::new(),
            "a key compares as hex, ignoring case"
        );
        Ok(())
    });
}

/// "Downgrades are manual": an earlier release is a downgrade, and a pair
/// whose order cannot be established is refused like one, never taken for
/// newer: a version that is not SemVer 2.0.0 (including a numeric identifier
/// with a leading zero, which a dotted-number reading would order after
/// `1.9.0`), two versions of equal precedence (build metadata only), and an
/// installed version that cannot be read.
#[test]
fn replacement_refuses_a_downgrade_and_an_unordered_release() {
    logged("replacement-downgrade", |log| {
        let unknown = vec![ContinuityBreak::ReleaseOrdering(ReleaseRelation::Unknown)];
        let downgrade = vec![ContinuityBreak::ReleaseOrdering(ReleaseRelation::Downgrade)];
        let cases = [
            ("an earlier release", "2.0.0", "1.0.0", downgrade.clone()),
            ("an earlier pre-release", "1.0.0", "1.0.0-rc.1", downgrade),
            (
                "a version that is not SemVer",
                "1.0.0",
                "2.0",
                unknown.clone(),
            ),
            ("a leading zero", "1.9.0", "1.010.0", unknown.clone()),
            (
                "build metadata only",
                "1.0.0+build.2",
                "1.0.0+build.1",
                unknown.clone(),
            ),
        ];
        for (case, before, after, expected) in cases {
            writeln!(log, "{case}: {before} -> {after}")?;
            assert_eq!(
                breaks(
                    signed(ACME, ACME_KEY, before),
                    signed(ACME, ACME_KEY, after)
                ),
                expected,
                "{case}"
            );
        }
        let unreadable = ReleaseFacts {
            version: None,
            ..signed(ACME, ACME_KEY, "1.0.0")
        };
        assert_eq!(
            breaks(unreadable, signed(ACME, ACME_KEY, "9.0.0")),
            unknown,
            "an installed version that cannot be read has no order"
        );
        Ok(())
    });
}

/// Release order is SemVer 2.0.0 precedence, computed from the two versions:
/// a release candidate continues to its release, and numeric identifiers
/// compare as numbers.
#[test]
fn replacement_orders_releases_by_semver_precedence() {
    logged("replacement-semver", |log| {
        for (before, after) in [
            ("1.0.0-rc.1", "1.0.0"),
            ("1.0.0-alpha", "1.0.0-alpha.1"),
            ("1.0.0-beta.2", "1.0.0-beta.11"),
            ("1.9.0", "1.10.0"),
            ("9.0.0", "10.0.0"),
            ("1.0.0", "1.0.1-rc.1"),
        ] {
            writeln!(log, "{before} -> {after}")?;
            assert_eq!(
                breaks(
                    signed(ACME, ACME_KEY, before),
                    signed(ACME, ACME_KEY, after)
                ),
                Vec::new(),
                "{before} -> {after} continues"
            );
        }
        assert_eq!(
            breaks(unsigned("1.0.0-rc.1"), unsigned("1.0.0")),
            Vec::new(),
            "an unsigned release continues an unsigned install the same way"
        );
        Ok(())
    });
}

/// Every break that applies is reported, in a fixed order: Extension,
/// publisher, immutable version, release order. A reinstall of the installed
/// version is held to its bytes rather than ordered.
#[test]
fn replacement_reports_every_break_in_a_fixed_order() {
    logged("replacement-break-order", |log| {
        let installed = with_content(signed(ACME, ACME_KEY, "2.0.0"), "aa");
        let other_extension = ContinuityBreak::ExtensionChanged {
            installed: EXTENSION.to_string(),
            incoming: "other".to_string(),
        };
        let other_publisher = publisher_change(
            (Some(ACME), Some(ACME_KEY)),
            (Some("mallory"), Some("cdcdcdcd")),
        );
        let same_version = ReleaseFacts {
            extension: "other",
            ..with_content(signed("mallory", "cdcdcdcd", "2.0.0"), "bb")
        };
        let found = breaks(installed, same_version);
        writeln!(log, "same version: {found:?}")?;
        assert_eq!(
            found,
            vec![
                other_extension.clone(),
                other_publisher.clone(),
                ContinuityBreak::ImmutableVersionChanged {
                    version: "2.0.0".to_string(),
                },
            ]
        );
        let earlier = ReleaseFacts {
            extension: "other",
            ..signed("mallory", "cdcdcdcd", "1.0.0")
        };
        assert_eq!(
            breaks(installed, earlier),
            vec![
                other_extension,
                other_publisher,
                ContinuityBreak::ReleaseOrdering(ReleaseRelation::Downgrade),
            ]
        );
        Ok(())
    });
}

/// A later release from the same publisher, a reinstall of the installed
/// release (same bytes, or bytes no record names), and a first install are
/// permitted, and reported as what they are.
#[test]
fn replacement_permits_an_upgrade_a_reinstall_and_a_first_install() {
    logged("replacement-permitted", |log| {
        let installed = [with_content(signed(ACME, ACME_KEY, "1.0.0"), "aa")];
        for (role, scope) in authorized() {
            writeln!(log, "{role:?} on {scope}")?;
            assert_eq!(
                check(role, scope, &[], signed(ACME, ACME_KEY, "1.0.0")),
                Ok(Replacement::FirstInstall)
            );
            assert_eq!(
                check(
                    role,
                    scope,
                    &installed,
                    with_content(signed(ACME, ACME_KEY, "1.0.0"), "AA"),
                ),
                Ok(Replacement::SameRelease)
            );
            assert_eq!(
                check(role, scope, &installed, signed(ACME, ACME_KEY, "1.0.0")),
                Ok(Replacement::SameRelease),
                "bytes the incoming side does not name compare as nothing"
            );
            assert_eq!(
                check(
                    role,
                    scope,
                    &installed,
                    signed(ACME, ACME_KEY, "1.1.0-rc.1")
                ),
                Ok(Replacement::Upgrade)
            );
        }
        assert_eq!(
            breaks(unsigned("1.0.0"), unsigned("1.0.0")),
            Vec::new(),
            "an unsigned tree re-added at its version continues"
        );
        Ok(())
    });
}

/// On a host that serves several tenants, a write is held to every installed
/// copy (each tenant's record, and the tree itself): continuing an older
/// record does not license rolling back the tree another record moved on.
#[test]
fn replacement_holds_every_installed_copy() {
    logged("replacement-every-copy", |log| {
        let copies = [
            signed(ACME, ACME_KEY, "1.0.0"),
            signed(ACME, ACME_KEY, "2.0.0"),
        ];
        let refused = check(
            InstallerRole::PlatformAdmin,
            InstallScope::Shared,
            &copies,
            signed(ACME, ACME_KEY, "1.5.0"),
        );
        writeln!(log, "{refused:?}")?;
        assert_eq!(
            refused,
            Err(ReplacementError::Discontinuous {
                extension: EXTENSION.to_string(),
                installed_version: Some("2.0.0".to_string()),
                incoming_version: Some("1.5.0".to_string()),
                breaks: vec![ContinuityBreak::ReleaseOrdering(ReleaseRelation::Downgrade)],
            })
        );
        let message = refused.unwrap_err().to_string();
        assert!(
            message.contains("'corrections' stays at 2.0.0; 1.5.0 cannot replace it"),
            "{message}"
        );
        assert_eq!(
            check(
                InstallerRole::PlatformAdmin,
                InstallScope::Shared,
                &copies,
                signed(ACME, ACME_KEY, "2.1.0"),
            ),
            Ok(Replacement::Upgrade)
        );
        Ok(())
    });
}

/// SEC-635: a tenant's administrator may not write a shared Extension (the tree
/// every tenant runs), nor another tenant's; a platform administrator may.
#[test]
fn replacement_refuses_a_tenant_admin_on_a_shared_extension_and_permits_a_platform_admin() {
    logged("replacement-authority", |log| {
        let installed = [signed(ACME, ACME_KEY, "1.0.0")];
        let upgrade = signed(ACME, ACME_KEY, "2.0.0");
        let tenant_a = InstallerRole::TenantAdmin { tenant: "tenant-a" };
        for (scope, scope_tenant) in [
            (InstallScope::Shared, None),
            (
                InstallScope::Tenant { tenant: "tenant-b" },
                Some("tenant-b".to_string()),
            ),
        ] {
            for copies in [&[][..], &installed[..]] {
                let refused = check(tenant_a, scope, copies, upgrade);
                writeln!(log, "{scope}: {refused:?}")?;
                assert_eq!(
                    refused,
                    Err(ReplacementError::Forbidden {
                        caller_tenant: "tenant-a".to_string(),
                        scope_tenant: scope_tenant.clone(),
                    })
                );
            }
        }
        assert!(
            check(tenant_a, InstallScope::Shared, &installed, upgrade)
                .unwrap_err()
                .to_string()
                .contains("may not install or update a shared Extension")
        );
        assert_eq!(
            check(
                InstallerRole::TenantAdmin { tenant: "" },
                InstallScope::Tenant { tenant: "" },
                &[],
                upgrade,
            ),
            Err(ReplacementError::Forbidden {
                caller_tenant: String::new(),
                scope_tenant: Some(String::new()),
            }),
            "an empty tenant never matches"
        );
        assert_eq!(
            check(
                InstallerRole::PlatformAdmin,
                InstallScope::Shared,
                &installed,
                upgrade
            ),
            Ok(Replacement::Upgrade)
        );
        Ok(())
    });
}

/// Authority is decided first: a caller who may not write the Extension is
/// told so, and learns nothing about what is installed.
#[test]
fn replacement_decides_authority_before_continuity() {
    logged("replacement-authority-first", |log| {
        let installed = [signed(ACME, ACME_KEY, "2.0.0")];
        let rollback = signed("mallory", "cdcdcdcd", "1.0.0");
        let refused = check(
            InstallerRole::TenantAdmin { tenant: "tenant-a" },
            InstallScope::Shared,
            &installed,
            rollback,
        );
        writeln!(log, "{refused:?}")?;
        assert!(matches!(refused, Err(ReplacementError::Forbidden { .. })));
        assert!(matches!(
            check(
                InstallerRole::PlatformAdmin,
                InstallScope::Shared,
                &installed,
                rollback
            ),
            Err(ReplacementError::Discontinuous { .. })
        ));
        Ok(())
    });
}

/// The update comparator applies the same rule, and the release order is the
/// versions' own: a caller's `Upgrade` does not let an earlier release
/// through, while a caller's `Downgrade` still holds a later one back.
#[test]
fn evaluate_update_applies_the_rule_and_never_takes_a_callers_upgrade() {
    logged("replacement-evaluate-update", |log| {
        let policies = UpdatePolicies {
            package_default: UpdatePolicy::AutoUpdateAlways,
            plugins: BTreeMap::new(),
        };
        let checks: BTreeMap<_, _> =
            HardCheck::ALL.into_iter().map(|check| (check, CheckStatus::Passed)).collect();
        let decide = |installed: &ExtensionRevision, candidate: &ExtensionRevision, relation| {
            evaluate_update(installed, candidate, &policies, relation, &checks)
        };
        let installed = revision(ACME, "ab", "2.0.0", "a");

        let earlier = decide(
            &installed,
            &revision(ACME, "ab", "1.0.0", "b"),
            ReleaseRelation::Upgrade,
        );
        writeln!(log, "earlier with a caller's Upgrade: {earlier:?}")?;
        assert_eq!(
            earlier.blockers,
            vec![UpdateBlocker::ReleaseOrdering(ReleaseRelation::Downgrade)]
        );
        assert!(!earlier.permits_automatic_update());

        let swapped = decide(
            &installed,
            &revision("mallory", "cd", "2.0.0", "b"),
            ReleaseRelation::Upgrade,
        );
        assert_eq!(
            swapped.blockers,
            vec![
                UpdateBlocker::PublisherChanged,
                UpdateBlocker::ImmutableVersionChanged,
                UpdateBlocker::ReleaseOrdering(ReleaseRelation::Unknown),
            ],
            "the rule's breaks, in its order, then the update's own demand for a newer release"
        );

        let release = decide(
            &revision(ACME, "ab", "2.1.0-rc.1", "a"),
            &revision(ACME, "ab", "2.1.0", "b"),
            ReleaseRelation::Upgrade,
        );
        assert_eq!(
            release.blockers,
            Vec::new(),
            "a release candidate updates to its release"
        );
        assert!(release.permits_automatic_update());

        let held_back = decide(
            &installed,
            &revision(ACME, "ab", "3.0.0", "b"),
            ReleaseRelation::Downgrade,
        );
        assert_eq!(
            held_back.blockers,
            vec![UpdateBlocker::ReleaseOrdering(ReleaseRelation::Downgrade)],
            "a caller's finding may still hold an update back"
        );
        Ok(())
    });
}
