// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The one replacement decision every install path shares
//! (`ah_extensions::replacement::check_replacement`): who may write an
//! Extension at all, and whether an incoming release continues the installed
//! one. The EX18 update comparator (`evaluate_update`) reports the same
//! decision as update blockers, and the last test proves the two agree.

mod support;

use std::collections::BTreeMap;
use std::io::Write;

use ah_extensions::capability::{CapabilitySubject, PartType};
use ah_extensions::replacement::{
    ContinuityBreak, InstallScope, InstallerRole, Replacement, ReplacementError,
    ReplacementRequest, check_replacement,
};
use ah_extensions::update_policy::{
    CheckStatus, ExtensionRevision, HardCheck, ReleaseRelation, UpdateBlocker, UpdatePolicies,
    UpdatePolicy, evaluate_update,
};
use support::logged;

const EXTENSION: &str = "corrections";
const ACME: &str = "acme";
const ACME_KEY: &str = "ab";

/// A package-only revision: `publisher` signed `version` with `key`, and
/// `bytes` stands for the artifact's content.
fn revision(publisher: &str, key: &str, version: &str, bytes: &str) -> ExtensionRevision {
    revision_of(EXTENSION, publisher, key, version, bytes)
}

fn revision_of(
    extension: &str,
    publisher: &str,
    key: &str,
    version: &str,
    bytes: &str,
) -> ExtensionRevision {
    let identity = CapabilitySubject::new(
        extension,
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

fn check(
    role: InstallerRole<'_>,
    scope: InstallScope<'_>,
    installed: Option<&ExtensionRevision>,
    incoming: &ExtensionRevision,
) -> Result<Replacement, ReplacementError> {
    let release = installed
        .map(|installed| ReleaseRelation::between(installed.version(), incoming.version()))
        .unwrap_or_default();
    check_replacement(&ReplacementRequest {
        role,
        scope,
        installed,
        incoming,
        release,
    })
}

fn breaks(result: Result<Replacement, ReplacementError>) -> Vec<ContinuityBreak> {
    match result {
        Err(ReplacementError::Discontinuous { breaks, .. }) => breaks,
        other => panic!("expected a continuity refusal, got {other:?}"),
    }
}

#[test]
fn replacement_refuses_a_publisher_change_from_every_writer() {
    logged("replacement-publisher-change", |log| {
        let installed = revision(ACME, ACME_KEY, "1.0.0", "a");
        // A newer release, otherwise acceptable, signed by another account,
        // with another key, or both.
        for (account, key) in [("mallory", ACME_KEY), (ACME, "cd"), ("mallory", "cd")] {
            let incoming = revision(account, key, "2.0.0", "b");
            for (role, scope) in authorized() {
                let result = check(role, scope, Some(&installed), &incoming);
                writeln!(log, "{account}/{key} by {role:?} on {scope:?}: {result:?}")?;
                let refusal = result.clone().unwrap_err();
                assert_eq!(
                    breaks(result),
                    vec![ContinuityBreak::PublisherChanged {
                        installed_account: ACME.into(),
                        installed_key: ACME_KEY.repeat(32),
                        incoming_account: account.into(),
                        incoming_key: key.repeat(32),
                    }],
                    "a publisher change is the only break of an otherwise valid upgrade"
                );
                // The refusal names both publishers and keeps the installed
                // version, so an operator can see what was refused.
                let message = refusal.to_string();
                assert!(
                    message.contains("'corrections' stays at 1.0.0"),
                    "{message}"
                );
                assert!(message.contains(&format!("from '{ACME}'")), "{message}");
                assert!(message.contains(&format!("to '{account}'")), "{message}");
            }
        }
        Ok(())
    });
}

#[test]
fn replacement_refuses_a_downgrade_and_an_unordered_release() {
    logged("replacement-downgrade", |log| {
        let installed = revision(ACME, ACME_KEY, "1.10.0", "a");
        for (role, scope) in authorized() {
            // Older by number, although "1.9.0" sorts after "1.10.0" as text.
            let older = revision(ACME, ACME_KEY, "1.9.0", "b");
            let result = check(role, scope, Some(&installed), &older);
            writeln!(log, "1.9.0 by {role:?} on {scope:?}: {result:?}")?;
            let message = result.clone().unwrap_err().to_string();
            assert!(
                message.contains("older than the installed one"),
                "{message}"
            );
            assert_eq!(
                breaks(result),
                vec![ContinuityBreak::ReleaseOrdering(ReleaseRelation::Downgrade)]
            );

            // An order that cannot be established is refused like a downgrade.
            for version in ["1.10.0-rc.1", "1.10", "1.010.0"] {
                let unordered = revision(ACME, ACME_KEY, version, "b");
                let result = check(role, scope, Some(&installed), &unordered);
                writeln!(log, "{version} by {role:?} on {scope:?}: {result:?}")?;
                assert_eq!(
                    breaks(result),
                    vec![ContinuityBreak::ReleaseOrdering(ReleaseRelation::Unknown)]
                );
            }

            // A trusted order supplied directly is honoured as given: a
            // release the version selection calls a downgrade is refused even
            // when its version string looks newer.
            let newer = revision(ACME, ACME_KEY, "2.0.0", "b");
            let result = check_replacement(&ReplacementRequest {
                role,
                scope,
                installed: Some(&installed),
                incoming: &newer,
                release: ReleaseRelation::Downgrade,
            });
            assert_eq!(
                breaks(result),
                vec![ContinuityBreak::ReleaseOrdering(ReleaseRelation::Downgrade)]
            );

            // Different bytes reusing the installed version are a trust
            // failure as well as not newer.
            let reused = revision(ACME, ACME_KEY, "1.10.0", "b");
            let result = check(role, scope, Some(&installed), &reused);
            writeln!(log, "reused 1.10.0 by {role:?} on {scope:?}: {result:?}")?;
            assert_eq!(
                breaks(result),
                vec![
                    ContinuityBreak::ImmutableVersionChanged {
                        version: "1.10.0".into()
                    },
                    ContinuityBreak::ReleaseOrdering(ReleaseRelation::Unknown),
                ]
            );
        }
        Ok(())
    });
}

#[test]
fn replacement_reports_every_break_in_a_fixed_order() {
    logged("replacement-every-break", |log| {
        let installed = revision(ACME, ACME_KEY, "2.0.0", "a");
        let incoming = revision_of("other", "mallory", "cd", "1.0.0", "b");
        let result = check(
            InstallerRole::PlatformAdmin,
            InstallScope::Shared,
            Some(&installed),
            &incoming,
        );
        writeln!(log, "{result:?}")?;
        assert_eq!(
            breaks(result),
            vec![
                ContinuityBreak::ExtensionChanged {
                    installed: EXTENSION.into(),
                    incoming: "other".into(),
                },
                ContinuityBreak::PublisherChanged {
                    installed_account: ACME.into(),
                    installed_key: ACME_KEY.repeat(32),
                    incoming_account: "mallory".into(),
                    incoming_key: "cd".repeat(32),
                },
                ContinuityBreak::ReleaseOrdering(ReleaseRelation::Downgrade),
            ]
        );

        // All four at once: another Extension from another publisher that
        // reuses the installed version, so no order can be established.
        let reused = revision_of("other", "mallory", "cd", "2.0.0", "b");
        let result = check(
            InstallerRole::PlatformAdmin,
            InstallScope::Shared,
            Some(&installed),
            &reused,
        );
        writeln!(log, "{result:?}")?;
        assert_eq!(
            breaks(result),
            vec![
                ContinuityBreak::ExtensionChanged {
                    installed: EXTENSION.into(),
                    incoming: "other".into(),
                },
                ContinuityBreak::PublisherChanged {
                    installed_account: ACME.into(),
                    installed_key: ACME_KEY.repeat(32),
                    incoming_account: "mallory".into(),
                    incoming_key: "cd".repeat(32),
                },
                ContinuityBreak::ImmutableVersionChanged {
                    version: "2.0.0".into(),
                },
                ContinuityBreak::ReleaseOrdering(ReleaseRelation::Unknown),
            ]
        );
        Ok(())
    });
}

#[test]
fn replacement_permits_a_same_publisher_upgrade_a_reinstall_and_a_first_install() {
    logged("replacement-upgrade", |log| {
        let installed = revision(ACME, ACME_KEY, "1.9.0", "a");
        for (role, scope) in authorized() {
            for version in ["1.10.0", "1.9.1", "2", "1.9.0.1"] {
                let newer = revision(ACME, ACME_KEY, version, "b");
                let result = check(role, scope, Some(&installed), &newer);
                writeln!(log, "{version} by {role:?} on {scope:?}: {result:?}")?;
                assert_eq!(result, Ok(Replacement::Upgrade));
            }
            // The installed artifact itself, byte for byte, whatever order
            // was supplied for it.
            for release in [
                ReleaseRelation::Upgrade,
                ReleaseRelation::Downgrade,
                ReleaseRelation::Unknown,
            ] {
                let result = check_replacement(&ReplacementRequest {
                    role,
                    scope,
                    installed: Some(&installed),
                    incoming: &installed.clone(),
                    release,
                });
                assert_eq!(result, Ok(Replacement::AlreadyInstalled));
            }
            // Nothing installed: there is nothing to continue.
            let first = revision("anyone", "cd", "0.1.0", "c");
            for release in [ReleaseRelation::Downgrade, ReleaseRelation::Unknown] {
                let result = check_replacement(&ReplacementRequest {
                    role,
                    scope,
                    installed: None,
                    incoming: &first,
                    release,
                });
                assert_eq!(result, Ok(Replacement::FirstInstall));
            }
        }
        Ok(())
    });
}

#[test]
fn replacement_refuses_a_tenant_admin_on_a_shared_extension_and_permits_a_platform_admin() {
    logged("replacement-authority", |log| {
        let installed = revision(ACME, ACME_KEY, "1.0.0", "a");
        let upgrade = revision(ACME, ACME_KEY, "2.0.0", "b");
        let tenant_a = InstallerRole::TenantAdmin { tenant: "tenant-a" };

        // Install (nothing installed yet), update (a valid upgrade) and an
        // identical reinstall: a tenant administrator writes none of them on
        // a shared Extension.
        for (what, current, incoming, permits) in [
            ("install", None, &upgrade, Replacement::FirstInstall),
            ("update", Some(&installed), &upgrade, Replacement::Upgrade),
            (
                "reinstall",
                Some(&installed),
                &installed,
                Replacement::AlreadyInstalled,
            ),
        ] {
            let refused = check(tenant_a, InstallScope::Shared, current, incoming);
            writeln!(log, "tenant-a {what} on shared: {refused:?}")?;
            assert_eq!(
                refused,
                Err(ReplacementError::Forbidden {
                    caller_tenant: "tenant-a".into(),
                    scope_tenant: None,
                })
            );
            let message = refused.unwrap_err().to_string();
            assert!(
                message.contains("tenant 'tenant-a' may not install or update a shared Extension"),
                "{message}"
            );

            let permitted = check(
                InstallerRole::PlatformAdmin,
                InstallScope::Shared,
                current,
                incoming,
            );
            writeln!(log, "platform admin {what} on shared: {permitted:?}")?;
            assert_eq!(permitted, Ok(permits));
        }

        // Its own tenant's Extension is a tenant administrator's to write;
        // another tenant's is not.
        assert_eq!(
            check(
                tenant_a,
                InstallScope::Tenant { tenant: "tenant-a" },
                Some(&installed),
                &upgrade
            ),
            Ok(Replacement::Upgrade)
        );
        let other = check(
            tenant_a,
            InstallScope::Tenant { tenant: "tenant-b" },
            Some(&installed),
            &upgrade,
        );
        writeln!(log, "tenant-a on tenant-b: {other:?}")?;
        assert_eq!(
            other,
            Err(ReplacementError::Forbidden {
                caller_tenant: "tenant-a".into(),
                scope_tenant: Some("tenant-b".into()),
            })
        );

        // An empty tenant identifier never matches, not even itself.
        assert!(matches!(
            check(
                InstallerRole::TenantAdmin { tenant: "" },
                InstallScope::Tenant { tenant: "" },
                None,
                &upgrade
            ),
            Err(ReplacementError::Forbidden { .. })
        ));
        Ok(())
    });
}

#[test]
fn replacement_decides_authority_before_continuity() {
    logged("replacement-authority-first", |log| {
        // A tenant administrator swapping the publisher of a shared Extension
        // AND rolling it back learns only that it may not write it.
        let installed = revision(ACME, ACME_KEY, "2.0.0", "a");
        let swap = revision("mallory", "cd", "1.0.0", "b");
        let result = check(
            InstallerRole::TenantAdmin { tenant: "tenant-b" },
            InstallScope::Shared,
            Some(&installed),
            &swap,
        );
        writeln!(log, "{result:?}")?;
        assert_eq!(
            result,
            Err(ReplacementError::Forbidden {
                caller_tenant: "tenant-b".into(),
                scope_tenant: None,
            })
        );
        Ok(())
    });
}

#[test]
fn release_relation_between_orders_dotted_numeric_versions() {
    logged("release-relation-between", |log| {
        for (installed, candidate, expected) in [
            ("1.0.0", "1.0.1", ReleaseRelation::Upgrade),
            ("1.9.0", "1.10.0", ReleaseRelation::Upgrade),
            ("1.10.0", "1.9.0", ReleaseRelation::Downgrade),
            ("9.0.0", "10.0.0", ReleaseRelation::Upgrade),
            ("2.0.0", "1.99.99", ReleaseRelation::Downgrade),
            ("1.0.0", "1.0.0.1", ReleaseRelation::Upgrade),
            ("1", "1.0.1", ReleaseRelation::Upgrade),
            // Two spellings of one release: neither is newer.
            ("1.0.0", "1.0.0", ReleaseRelation::Unknown),
            ("1.0", "1.0.0", ReleaseRelation::Unknown),
            ("1.0.0", "1", ReleaseRelation::Unknown),
            ("1.1", "1.01", ReleaseRelation::Unknown),
            // Not a dotted numeric release.
            ("1.0.0", "1.0.1-rc.1", ReleaseRelation::Unknown),
            ("1.0.0", "1.0.1+build", ReleaseRelation::Unknown),
            ("1.0.0", "+2.0.0", ReleaseRelation::Unknown),
            ("1.0.0", "2..0", ReleaseRelation::Unknown),
            ("1.0.0", "", ReleaseRelation::Unknown),
            ("1.0.0", "v2.0.0", ReleaseRelation::Unknown),
            ("1.0.0", "18446744073709551616", ReleaseRelation::Unknown),
            ("latest", "1.0.0", ReleaseRelation::Unknown),
        ] {
            let relation = ReleaseRelation::between(installed, candidate);
            writeln!(log, "{installed:?} -> {candidate:?}: {relation:?}")?;
            assert_eq!(relation, expected, "{installed:?} -> {candidate:?}");
        }
        Ok(())
    });
}

/// The EX18 update comparator reports exactly the shared decision's breaks,
/// as update blockers in the same order: the update path and an install path
/// refuse the same releases for the same reasons.
#[test]
fn evaluate_update_reports_the_shared_replacement_decision() {
    logged("replacement-update-agreement", |log| {
        let checks: BTreeMap<_, _> =
            HardCheck::ALL.into_iter().map(|check| (check, CheckStatus::Passed)).collect();
        let policies = UpdatePolicies {
            package_default: UpdatePolicy::AutoUpdateAlways,
            plugins: BTreeMap::new(),
        };
        let installed = revision(ACME, ACME_KEY, "1.5.0", "a");
        let candidates = [
            revision(ACME, ACME_KEY, "1.6.0", "b"),
            revision(ACME, ACME_KEY, "1.4.0", "b"),
            revision(ACME, ACME_KEY, "1.5.0", "b"),
            revision(ACME, ACME_KEY, "1.5.0", "a"),
            revision(ACME, "cd", "1.6.0", "b"),
            revision("mallory", ACME_KEY, "1.4.0", "b"),
            revision_of("other", ACME, ACME_KEY, "1.6.0", "b"),
        ];
        for candidate in &candidates {
            for relation in [
                ReleaseRelation::Upgrade,
                ReleaseRelation::Downgrade,
                ReleaseRelation::Unknown,
            ] {
                let shared = check_replacement(&ReplacementRequest {
                    role: InstallerRole::PlatformAdmin,
                    scope: InstallScope::Shared,
                    installed: Some(&installed),
                    incoming: candidate,
                    release: relation,
                });
                let expected: Vec<UpdateBlocker> = match &shared {
                    Ok(_) => Vec::new(),
                    Err(ReplacementError::Discontinuous { breaks, .. }) => breaks
                        .iter()
                        .map(|broken| match broken {
                            ContinuityBreak::ExtensionChanged { .. } => {
                                UpdateBlocker::ExtensionChanged
                            }
                            ContinuityBreak::PublisherChanged { .. } => {
                                UpdateBlocker::PublisherChanged
                            }
                            ContinuityBreak::ImmutableVersionChanged { .. } => {
                                UpdateBlocker::ImmutableVersionChanged
                            }
                            ContinuityBreak::ReleaseOrdering(relation) => {
                                UpdateBlocker::ReleaseOrdering(*relation)
                            }
                        })
                        .collect(),
                    Err(forbidden) => panic!("the platform is never forbidden: {forbidden}"),
                };
                let decision = evaluate_update(&installed, candidate, &policies, relation, &checks);
                writeln!(
                    log,
                    "{} {relation:?}: shared={shared:?} update={:?}",
                    candidate.version(),
                    decision.blockers
                )?;
                // Every hard check passed and the policy delegates everything,
                // so the decision's only blockers are the shared decision's.
                assert_eq!(decision.blockers, expected);
                assert_eq!(
                    decision.already_installed,
                    shared == Ok(Replacement::AlreadyInstalled)
                );
                assert_eq!(
                    decision.permits_automatic_update(),
                    shared == Ok(Replacement::Upgrade)
                );
            }
        }

        // The comparator's own blockers, written out rather than derived from
        // the shared decision: the order `evaluate_update` reported before it
        // delegated (Extension, publisher, immutable version, release order).
        let swapped = revision_of("other", "mallory", "cd", "1.5.0", "b");
        let decision = evaluate_update(
            &installed,
            &swapped,
            &policies,
            ReleaseRelation::Unknown,
            &checks,
        );
        writeln!(log, "swapped: {:?}", decision.blockers)?;
        assert_eq!(
            decision.blockers,
            vec![
                UpdateBlocker::ExtensionChanged,
                UpdateBlocker::PublisherChanged,
                UpdateBlocker::ImmutableVersionChanged,
                UpdateBlocker::ReleaseOrdering(ReleaseRelation::Unknown),
            ]
        );
        Ok(())
    });
}
