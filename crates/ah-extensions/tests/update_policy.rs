// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real public decision engine; no pretend signature checks or installer mock.

mod support;

use std::collections::BTreeMap;
use std::io::Write;

use ah_extensions::capability::*;
use ah_extensions::update_policy::*;
use support::logged;

const POLICIES: [UpdatePolicy; 3] = [
    UpdatePolicy::OnlyManualUpdate,
    UpdatePolicy::AutoUpdateOnlyWithTheSameCapabilities,
    UpdatePolicy::AutoUpdateAlways,
];

// An independent oracle: deleting a production registry entry must not silently
// remove that check from both the decision and its regression test.
const REQUIRED_CHECKS: [HardCheck; 8] = [
    HardCheck::SignatureAndContent,
    HardCheck::ImmutableVersion,
    HardCheck::Revocation,
    HardCheck::Entitlement,
    HardCheck::AdministratorCeiling,
    HardCheck::Protocol,
    HardCheck::Platform,
    HardCheck::RuntimeConfinement,
];

fn subject(part_type: PartType, id: &str) -> CapabilitySubject {
    CapabilitySubject::new("corrections", part_type, id, "publisher", "ab".repeat(32)).unwrap()
}

fn envelope_of(
    part_type: PartType,
    id: &str,
    paths: &[&str],
    required: bool,
) -> CapabilityEnvelope {
    let requests = paths.iter().map(|path| CapabilityRequest {
        name: CapabilityName::ProjectRead,
        scope: CapabilityScope::ProjectSubtree {
            path: (*path).into(),
        },
        required,
        reason: "explanation".into(),
    });
    CapabilityEnvelope::new(subject(part_type, id), requests).unwrap()
}

fn part(
    part_type: PartType,
    id: &str,
    paths: &[&str],
    required: bool,
    content: &str,
) -> PartRevision {
    PartRevision::new(
        envelope_of(part_type, id, paths, required),
        &content.repeat(64),
    )
    .unwrap()
}

fn revision(version: &str, payload: &str, parts: Vec<PartRevision>) -> ExtensionRevision {
    ExtensionRevision::new(
        subject(PartType::Payload, "package"),
        version,
        &if version == "1.0.0" { "a" } else { "b" }.repeat(64),
        &payload.repeat(64),
        parts,
    )
    .unwrap()
}

fn checks() -> BTreeMap<HardCheck, CheckStatus> {
    REQUIRED_CHECKS.into_iter().map(|check| (check, CheckStatus::Passed)).collect()
}

fn policies(policy: UpdatePolicy) -> UpdatePolicies {
    UpdatePolicies {
        package_default: policy,
        plugins: BTreeMap::new(),
    }
}

#[test]
fn update_policy_strings_are_strict_and_default_to_manual() {
    logged("policy-strings", |log| {
        let names = [
            "only-manual-update",
            "auto-update-only-with-the-same-capabilities",
            "auto-update-always",
        ];
        for (name, policy) in names.into_iter().zip(POLICIES) {
            writeln!(log, "{name}: {policy:?}")?;
            assert_eq!(
                serde_json::from_value::<UpdatePolicy>(serde_json::json!(name))?,
                policy
            );
            assert_eq!(serde_json::to_value(policy)?, serde_json::json!(name));
        }
        for invalid in [
            "always",
            "auto_update_always",
            "AUTO-UPDATE-ALWAYS",
            "privileged",
            "",
            "manual",
        ] {
            let result = serde_json::from_value::<UpdatePolicy>(serde_json::json!(invalid));
            writeln!(log, "invalid={invalid:?}: {result:?}")?;
            assert!(result.is_err());
        }
        assert_eq!(UpdatePolicy::default(), UpdatePolicy::OnlyManualUpdate);
        assert_eq!(
            UpdatePolicies::default().package_default,
            UpdatePolicy::OnlyManualUpdate
        );
        assert_eq!(CheckStatus::default(), CheckStatus::Unchecked);
        assert_eq!(ReleaseRelation::default(), ReleaseRelation::Unknown);
        Ok(())
    });
}

#[test]
fn update_policy_matrix_is_atomic_across_plugin_types() {
    logged("policy-matrix", |log| {
        for part_type in [
            PartType::AgentNative,
            PartType::UiPlugin,
            PartType::ActiveProxy,
            PartType::Credential,
            PartType::McpServer,
        ] {
            for (label, before, after, same) in [
                (
                    "equal",
                    vec![part(part_type, "pilot", &["src"], true, "1")],
                    vec![part(part_type, "pilot", &["src"], true, "2")],
                    true,
                ),
                (
                    "widen",
                    vec![part(part_type, "pilot", &["src/lib"], true, "1")],
                    vec![part(part_type, "pilot", &["src"], true, "2")],
                    false,
                ),
                (
                    "narrow",
                    vec![part(part_type, "pilot", &["src"], true, "1")],
                    vec![part(part_type, "pilot", &["src/lib"], true, "2")],
                    false,
                ),
                (
                    "add-capability",
                    vec![part(part_type, "pilot", &["src"], true, "1")],
                    vec![part(part_type, "pilot", &["src", "tests"], true, "2")],
                    false,
                ),
                (
                    "remove-capability",
                    vec![part(part_type, "pilot", &["src"], true, "1")],
                    vec![part(part_type, "pilot", &[], true, "2")],
                    false,
                ),
                (
                    "requiredness",
                    vec![part(part_type, "pilot", &["src"], true, "1")],
                    vec![part(part_type, "pilot", &["src"], false, "2")],
                    false,
                ),
                (
                    "add-part",
                    vec![],
                    vec![part(part_type, "pilot", &[], false, "2")],
                    false,
                ),
                (
                    "remove-part",
                    vec![part(part_type, "pilot", &[], false, "1")],
                    vec![],
                    false,
                ),
            ] {
                let installed = revision("1.0.0", "f", before);
                let candidate = revision("2.0.0", "f", after);
                for policy in POLICIES {
                    let decision = evaluate_update(
                        &installed,
                        &candidate,
                        &policies(policy),
                        ReleaseRelation::Upgrade,
                        &checks(),
                    );
                    writeln!(log, "{part_type:?}/{label}/{policy:?}: {decision:#?}")?;
                    let expected = policy == UpdatePolicy::AutoUpdateAlways
                        || (policy == UpdatePolicy::AutoUpdateOnlyWithTheSameCapabilities && same);
                    assert_eq!(
                        decision.permits_automatic_update(),
                        expected,
                        "{part_type:?}/{label}/{policy:?}"
                    );
                    assert_eq!(decision.subjects.len(), 1);
                    if !expected {
                        let reason = if policy == UpdatePolicy::OnlyManualUpdate {
                            UpdateBlocker::ManualPolicy
                        } else {
                            UpdateBlocker::CapabilitiesChanged
                        };
                        assert_eq!(decision.subjects[0].blockers, vec![reason]);
                    }
                }
            }
        }
        Ok(())
    });
}

#[test]
fn update_unchanged_manual_plugins_are_not_atomic_update_barriers() {
    logged("unchanged-part", |log| {
        let installed = revision(
            "1.0.0",
            "f",
            vec![
                part(PartType::UiPlugin, "ui", &[], false, "1"),
                part(PartType::ActiveProxy, "pilot", &["src"], true, "1"),
            ],
        );
        let candidate = revision(
            "2.0.0",
            "f",
            vec![
                part(PartType::UiPlugin, "ui", &[], false, "1"),
                part(PartType::ActiveProxy, "pilot", &["src"], true, "2"),
            ],
        );
        let mut policies = UpdatePolicies::default();
        policies.plugins.insert(
            PartKey {
                part_type: PartType::ActiveProxy,
                part_id: "pilot".into(),
            },
            UpdatePolicy::AutoUpdateOnlyWithTheSameCapabilities,
        );
        let decision = evaluate_update(
            &installed,
            &candidate,
            &policies,
            ReleaseRelation::Upgrade,
            &checks(),
        );
        writeln!(log, "unchanged manual={decision:#?}")?;
        assert!(decision.permits_automatic_update());
        assert_eq!(decision.subjects.len(), 1);
        assert_eq!(
            decision.subjects[0].part.as_ref().unwrap().part_type,
            PartType::ActiveProxy
        );
        // Now both change: the unchanged/manual exemption cannot hide a UI rewrite.
        let changed = revision(
            "2.0.0",
            "f",
            vec![
                part(PartType::UiPlugin, "ui", &[], false, "2"),
                part(PartType::ActiveProxy, "pilot", &["src"], true, "2"),
            ],
        );
        let decision = evaluate_update(
            &installed,
            &changed,
            &policies,
            ReleaseRelation::Upgrade,
            &checks(),
        );
        writeln!(log, "changed manual={decision:#?}")?;
        assert!(!decision.permits_automatic_update());
        assert_eq!(decision.subjects.len(), 2);
        assert!(
            decision
                .subjects
                .iter()
                .any(|s| s.blockers == vec![UpdateBlocker::ManualPolicy])
        );
        Ok(())
    });
}

#[test]
fn update_hard_blockers_and_unchecked_inputs_block_every_policy() {
    logged("hard-blockers", |log| {
        assert_eq!(HardCheck::ALL.as_slice(), REQUIRED_CHECKS.as_slice());
        let installed = revision(
            "1.0.0",
            "f",
            vec![part(PartType::ActiveProxy, "pilot", &["src"], true, "1")],
        );
        let candidate = revision(
            "2.0.0",
            "f",
            vec![part(PartType::ActiveProxy, "pilot", &["src"], true, "2")],
        );
        for policy in POLICIES {
            for check in REQUIRED_CHECKS {
                for status in [
                    Some(CheckStatus::Blocked),
                    Some(CheckStatus::Unchecked),
                    None,
                ] {
                    let mut input = checks();
                    if let Some(status) = status {
                        input.insert(check, status);
                    } else {
                        input.remove(&check);
                    }
                    let decision = evaluate_update(
                        &installed,
                        &candidate,
                        &policies(policy),
                        ReleaseRelation::Upgrade,
                        &input,
                    );
                    writeln!(log, "{policy:?}/{check:?}/{status:?}: {decision:#?}")?;
                    assert!(!decision.permits_automatic_update());
                    assert!(decision.blockers.contains(&UpdateBlocker::HardCheck {
                        check,
                        status: status.unwrap_or_default()
                    }));
                }
            }
            for relation in [ReleaseRelation::Downgrade, ReleaseRelation::Unknown] {
                let decision = evaluate_update(
                    &installed,
                    &candidate,
                    &policies(policy),
                    relation,
                    &checks(),
                );
                writeln!(log, "{policy:?}/{relation:?}: {decision:?}")?;
                assert!(!decision.permits_automatic_update());
                assert!(decision.blockers.contains(&UpdateBlocker::ReleaseOrdering(relation)));
            }
        }
        Ok(())
    });
}

#[test]
fn update_publisher_account_key_and_extra_changes_require_review() {
    logged("publisher-continuity", |log| {
        let installed = revision("1.0.0", "f", vec![]);
        for (name, publisher, key, blocker) in [
            ("other", "publisher", "ab", UpdateBlocker::ExtensionChanged),
            (
                "corrections",
                "other",
                "ab",
                UpdateBlocker::PublisherChanged,
            ),
            (
                "corrections",
                "publisher",
                "cd",
                UpdateBlocker::PublisherChanged,
            ),
        ] {
            let identity = CapabilitySubject::new(
                name,
                PartType::Payload,
                "package",
                publisher,
                key.repeat(32),
            )?;
            let candidate =
                ExtensionRevision::new(identity, "2.0.0", &"b".repeat(64), &"f".repeat(64), [])?;
            for policy in POLICIES {
                let decision = evaluate_update(
                    &installed,
                    &candidate,
                    &policies(policy),
                    ReleaseRelation::Upgrade,
                    &checks(),
                );
                writeln!(log, "{name}/{publisher}/{key}/{policy:?}: {decision:?}")?;
                assert!(!decision.permits_automatic_update());
                assert!(decision.blockers.contains(&blocker));
            }
        }
        Ok(())
    });
}

#[test]
fn update_complete_snapshot_rejects_malformed_and_duplicate_identities() {
    logged("snapshot-validation", |log| {
        let pilot = part(PartType::ActiveProxy, "pilot", &["src"], true, "1");
        let result = ExtensionRevision::new(
            subject(PartType::Payload, "package"),
            "1.0.0",
            &"a".repeat(64),
            &"b".repeat(64),
            [pilot.clone(), pilot.clone()],
        );
        writeln!(log, "duplicate={result:?}")?;
        assert_eq!(result, Err(UpdateInputError::DuplicatePart));
        let different = CapabilitySubject::new(
            "other",
            PartType::Payload,
            "package",
            "publisher",
            "ab".repeat(32),
        )?;
        let result = ExtensionRevision::new(
            different,
            "1.0.0",
            &"a".repeat(64),
            &"b".repeat(64),
            [pilot.clone()],
        );
        writeln!(log, "different extra={result:?}")?;
        assert_eq!(
            result,
            Err(UpdateInputError::Capability(
                CapabilityError::SubjectMismatch
            ))
        );
        for invalid in ["", "short", &"x".repeat(64)] {
            assert_eq!(
                PartRevision::new(
                    envelope_of(PartType::ActiveProxy, "pilot", &["src"], true),
                    invalid
                ),
                Err(UpdateInputError::Digest)
            );
        }
        for invalid in ["", " 1.0", "1.0\n"] {
            assert_eq!(
                ExtensionRevision::new(
                    subject(PartType::Payload, "package"),
                    invalid,
                    &"a".repeat(64),
                    &"b".repeat(64),
                    []
                ),
                Err(UpdateInputError::Version)
            );
        }
        assert_eq!(
            ExtensionRevision::new(
                subject(PartType::ActiveProxy, "package"),
                "1.0.0",
                &"a".repeat(64),
                &"b".repeat(64),
                []
            ),
            Err(UpdateInputError::PackageIdentity)
        );
        Ok(())
    });
}

#[test]
fn update_immutable_versions_and_identical_candidates_never_install_automatically() {
    logged("immutable-version", |log| {
        let installed = revision("1.0.0", "f", vec![]);
        let changed = ExtensionRevision::new(
            subject(PartType::Payload, "package"),
            "1.0.0",
            &"b".repeat(64),
            &"f".repeat(64),
            [],
        )?;
        for policy in POLICIES {
            let identical = evaluate_update(
                &installed,
                &installed,
                &policies(policy),
                ReleaseRelation::Upgrade,
                &checks(),
            );
            writeln!(log, "identical/{policy:?}={identical:?}")?;
            assert!(identical.already_installed);
            assert!(identical.subjects.is_empty());
            assert!(!identical.permits_automatic_update());
            let decision = evaluate_update(
                &installed,
                &changed,
                &policies(policy),
                ReleaseRelation::Upgrade,
                &checks(),
            );
            writeln!(log, "changed/{policy:?}={decision:?}")?;
            assert!(!decision.permits_automatic_update());
            assert!(decision.blockers.contains(&UpdateBlocker::ImmutableVersionChanged));
        }
        Ok(())
    });
}

#[test]
fn update_metadata_only_release_requires_package_consent() {
    logged("metadata-only-consent", |log| {
        for unchanged_parts in [
            vec![],
            vec![part(PartType::ActiveProxy, "pilot", &["src"], true, "1")],
        ] {
            let installed = revision("1.0.0", "f", unchanged_parts.clone());
            let candidate = revision("2.0.0", "f", unchanged_parts);
            for policy in POLICIES {
                let decision = evaluate_update(
                    &installed,
                    &candidate,
                    &policies(policy),
                    ReleaseRelation::Upgrade,
                    &checks(),
                );
                writeln!(log, "{policy:?}: {decision:#?}")?;
                assert!(!decision.already_installed);
                assert!(decision.blockers.is_empty());
                let blockers = if policy == UpdatePolicy::OnlyManualUpdate {
                    vec![UpdateBlocker::ManualPolicy]
                } else {
                    vec![]
                };
                assert_eq!(
                    decision.subjects,
                    vec![SubjectUpdateDecision {
                        part: None,
                        policy,
                        blockers
                    }]
                );
                assert_eq!(
                    decision.permits_automatic_update(),
                    policy != UpdatePolicy::OnlyManualUpdate
                );
            }
        }
        Ok(())
    });
}

#[test]
fn update_identical_part_names_keep_independent_typed_policies() {
    logged("typed-policy-isolation", |log| {
        for (first, second) in [
            (PartType::AgentNative, PartType::UiPlugin),
            (PartType::AgentNative, PartType::ActiveProxy),
            (PartType::UiPlugin, PartType::ActiveProxy),
        ] {
            let installed = revision(
                "1.0.0",
                "f",
                vec![
                    part(first, "same-id", &["src"], true, "1"),
                    part(second, "same-id", &["src"], true, "1"),
                ],
            );
            let candidate = revision(
                "2.0.0",
                "f",
                vec![
                    part(first, "same-id", &["src"], true, "2"),
                    part(second, "same-id", &["src"], true, "2"),
                ],
            );
            let first_key = PartKey {
                part_type: first,
                part_id: "same-id".into(),
            };
            let second_key = PartKey {
                part_type: second,
                part_id: "same-id".into(),
            };
            let mut resolved = UpdatePolicies::default();
            resolved.plugins.insert(first_key.clone(), UpdatePolicy::AutoUpdateAlways);
            let decision = evaluate_update(
                &installed,
                &candidate,
                &resolved,
                ReleaseRelation::Upgrade,
                &checks(),
            );
            writeln!(log, "first override only: {decision:#?}")?;
            assert!(decision.blockers.is_empty());
            assert_eq!(
                decision.subjects,
                vec![
                    SubjectUpdateDecision {
                        part: Some(first_key),
                        policy: UpdatePolicy::AutoUpdateAlways,
                        blockers: vec![],
                    },
                    SubjectUpdateDecision {
                        part: Some(second_key.clone()),
                        policy: UpdatePolicy::OnlyManualUpdate,
                        blockers: vec![UpdateBlocker::ManualPolicy],
                    },
                ]
            );
            assert!(!decision.permits_automatic_update());
            resolved.plugins.insert(
                second_key,
                UpdatePolicy::AutoUpdateOnlyWithTheSameCapabilities,
            );
            let decision = evaluate_update(
                &installed,
                &candidate,
                &resolved,
                ReleaseRelation::Upgrade,
                &checks(),
            );
            writeln!(log, "both typed overrides: {decision:#?}")?;
            assert!(decision.permits_automatic_update());
            assert_eq!(decision.subjects.len(), 2);
        }
        Ok(())
    });
}

#[test]
fn update_snapshot_rejects_publisher_account_and_key_mismatch_independently() {
    logged("snapshot-publisher-isolation", |log| {
        for (publisher, key) in [("other-publisher", "ab"), ("publisher", "cd")] {
            let identity = CapabilitySubject::new(
                "corrections",
                PartType::Payload,
                "package",
                publisher,
                key.repeat(32),
            )?;
            let result = ExtensionRevision::new(
                identity,
                "1.0.0",
                &"a".repeat(64),
                &"f".repeat(64),
                [part(PartType::ActiveProxy, "pilot", &["src"], true, "1")],
            );
            writeln!(log, "{publisher}/{key}: {result:?}")?;
            assert_eq!(
                result,
                Err(UpdateInputError::Capability(
                    CapabilityError::SubjectMismatch
                ))
            );
        }
        Ok(())
    });
}

#[test]
fn update_non_plugin_payload_uses_default_and_invalid_overrides_fail_closed() {
    logged("package-policy", |log| {
        let installed = revision(
            "1.0.0",
            "e",
            vec![part(PartType::McpServer, "server", &[], false, "1")],
        );
        let candidate = revision(
            "2.0.0",
            "f",
            vec![part(PartType::McpServer, "server", &[], false, "1")],
        );
        for policy in POLICIES {
            let decision = evaluate_update(
                &installed,
                &candidate,
                &policies(policy),
                ReleaseRelation::Upgrade,
                &checks(),
            );
            writeln!(log, "payload/{policy:?}: {decision:?}")?;
            assert_eq!(
                decision.permits_automatic_update(),
                policy != UpdatePolicy::OnlyManualUpdate
            );
            assert_eq!(decision.subjects.len(), 1);
            assert_eq!(decision.subjects[0].part, None);
            assert_eq!(decision.subjects[0].policy, policy);
        }
        for key in [
            PartKey {
                part_type: PartType::McpServer,
                part_id: "server".into(),
            },
            PartKey {
                part_type: PartType::ActiveProxy,
                part_id: "absent".into(),
            },
        ] {
            let mut policy = policies(UpdatePolicy::AutoUpdateAlways);
            policy.plugins.insert(key.clone(), UpdatePolicy::AutoUpdateAlways);
            let decision = evaluate_update(
                &installed,
                &candidate,
                &policy,
                ReleaseRelation::Upgrade,
                &checks(),
            );
            writeln!(log, "invalid override={key:?}: {decision:?}")?;
            assert!(!decision.permits_automatic_update());
            assert!(decision.blockers.contains(&UpdateBlocker::InvalidPluginOverride(key)));
        }
        Ok(())
    });
}
