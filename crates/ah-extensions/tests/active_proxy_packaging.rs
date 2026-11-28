// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real signed package capture, immutable requests and shared policy regressions.

#[path = "support/active_proxy_fixture.rs"]
mod fixture;
mod support;

use ah_extensions::active_proxy::*;
use ah_extensions::capability::*;
use ah_extensions::update_policy::*;
use ah_extensions::{Extension, PublisherIdentity, Registry, load_extension};
use std::{collections::BTreeMap, fs, io::Write, path::Path};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

fn source(root: &Path, version: &str) -> Result<ActiveProxyManifest> {
    fs::create_dir_all(root)?;
    fs::write(
        root.join("extra.toml"),
        format!(
            "name='mixed'\nversion='{version}'\ndescription='Mixed signed package'\n[[skills]]\npath='skill.md'\n[[plugins]]\nname='native-fixture'\n"
        ),
    )?;
    fs::write(root.join("skill.md"), "# Test skill")?;
    fixture::append_parts(root)
}

fn publish(
    root: &Path,
    registry: &Registry,
    publisher: &PublisherIdentity,
    version: &str,
    manifest: &ActiveProxyManifest,
    code: &[u8],
) -> Result<ah_extensions::VerifiedArtifact> {
    source(root, version)?;
    fs::write(root.join("active/plugin.toml"), toml::to_string(manifest)?)?;
    fs::write(root.join("active/plugin.exe"), code)?;
    registry.publish(&load_extension(root)?, root, publisher)?;
    Ok(registry.verify("mixed", version)?)
}

fn policy_revision(verified: &ah_extensions::VerifiedArtifact) -> Result<ExtensionRevision> {
    let requests = verified.active_proxy_requests()?.remove(0);
    let subject = CapabilitySubject::new(
        "mixed",
        PartType::Payload,
        "package",
        verified.authenticated_publisher_id().unwrap(),
        verified.publisher_key(),
    )?;
    // Non-part payload is unchanged in these fixtures; the real verified whole
    // digest conservatively marks the Active Proxy subject changed. No request
    // is reconstructed from hand-authored constants.
    Ok(ExtensionRevision::new(
        subject,
        &verified.identity().version,
        &verified.identity().content_hash,
        blake3::hash(b"unchanged fixture skill and UI").to_hex().as_str(),
        [PartRevision::new(
            requests,
            &verified.identity().content_hash,
        )?],
    )?)
}

fn same_capabilities(
    a: &ah_extensions::VerifiedArtifact,
    b: &ah_extensions::VerifiedArtifact,
) -> Result<bool> {
    let checks: BTreeMap<_, _> = [
        HardCheck::SignatureAndContent,
        HardCheck::ImmutableVersion,
        HardCheck::Revocation,
        HardCheck::Entitlement,
        HardCheck::AdministratorCeiling,
        HardCheck::Protocol,
        HardCheck::Platform,
        HardCheck::RuntimeConfinement,
    ]
    .into_iter()
    .map(|c| (c, CheckStatus::Passed))
    .collect();
    // Hard checks here are an explicit pure-comparator test input, not a claim
    // that the unimplemented runtime can confine these requested capabilities.
    Ok(evaluate_update(
        &policy_revision(a)?,
        &policy_revision(b)?,
        &UpdatePolicies {
            package_default: UpdatePolicy::AutoUpdateOnlyWithTheSameCapabilities,
            plugins: BTreeMap::new(),
        },
        ReleaseRelation::Upgrade,
        &checks,
    )
    .permits_automatic_update())
}

#[test]
fn test_active_proxy_capture_rejects_mismatched_declared_digests() {
    support::logged("active_proxy_declared_digests", |log| {
        let temp = tempfile::tempdir()?;
        let src = temp.path().join("source");
        let mut valid = source(&src, "1.0.0")?;
        let fixture_bytes = b"{\"case\":\"captured-composition\"}";
        fs::write(src.join("active/composition.json"), fixture_bytes)?;
        valid.rules[0].compatibility_fixtures = vec![Resource {
            path: "active/composition.json".into(),
            digest: payload_digest(fixture_bytes),
        }];
        let manifest_path = src.join("active/plugin.toml");
        let encoded = toml::to_string(&valid)?;
        fs::write(&manifest_path, &encoded)?;
        load_extension(&src)?;
        writeln!(
            log,
            "valid unsigned capture accepted before negative controls"
        )?;

        // Exercise capture itself: no publisher, signature, stored artifact
        // address or registry verification can mask a missing reference check.
        for slot in 0..3 {
            let mut invalid = valid.clone();
            let (path, digest) = match slot {
                0 => {
                    let entry = &mut invalid.entrypoints[0];
                    (&entry.path, &mut entry.digest)
                }
                1 => {
                    let resource = &mut invalid.resources[0];
                    (&resource.path, &mut resource.digest)
                }
                _ => {
                    let resource = &mut invalid.rules[0].compatibility_fixtures[0];
                    (&resource.path, &mut resource.digest)
                }
            };
            let path = path.clone();
            *digest = "00".repeat(32); // Valid digest grammar, wrong unchanged bytes.
            fs::write(&manifest_path, toml::to_string(&invalid)?)?;
            let error =
                load_extension(&src).expect_err("capture accepted a mismatched declared digest");
            writeln!(log, "rejected {path}: {error}")?;
            assert!(
                error
                    .to_string()
                    .contains(&format!("Active Proxy referenced digest mismatch: {path}")),
                "unexpected rejection for {path}: {error}"
            );

            fs::write(&manifest_path, &encoded)?;
            load_extension(&src)?;
            writeln!(log, "restored valid capture accepted after {path}")?;
        }
        Ok(())
    });
}

#[test]
fn test_active_proxy_signed_capture_and_security_dimensions() {
    support::logged("active_proxy_signed_dimensions", |log| {
        let temp = tempfile::tempdir()?;
        let src = temp.path().join("source");
        let registry = Registry::new(temp.path().join("market"));
        let publisher = PublisherIdentity::from_seed("publisher", [81; 32]);
        let baseline = source(&src, "1.0.0")?;
        let original = publish(&src, &registry, &publisher, "1.0.0", &baseline, b"")?;
        assert!(original.info().privileged && original.info().affects_sessions);
        assert_eq!(original.info().ui_plugins, ["ui-panel"]);
        assert_eq!(original.info().plugins, ["native-fixture"]);
        assert_eq!(
            original.info().active_proxy_plugins[0].state,
            ActiveProxyAvailability::GrantBlockedRuntimeUnavailable
        );
        assert_eq!(
            original.active_proxy_requests()?[0].subject().publisher(),
            "publisher"
        );
        assert_eq!(
            original.active_proxy_requests()?[0].subject().publisher_key(),
            publisher.designation().ed25519_public
        );

        let mut code_update = baseline.clone();
        code_update.entrypoints[0].digest = blake3::hash(b"new code").to_hex().to_string();
        code_update.rules[0].revision = "2".into();
        let changed = publish(
            &src,
            &registry,
            &publisher,
            "1.0.1",
            &code_update,
            b"new code",
        )?;
        assert_ne!(
            original.identity().content_hash,
            changed.identity().content_hash
        );
        assert!(same_capabilities(&original, &changed)?);

        let mut variants = Vec::new();
        let mut m = baseline.clone();
        m.item_kinds.pop();
        variants.push(("item-kind", m));
        let mut m = baseline.clone();
        m.rules[0].read_set.push(ResponseTarget::ToolField {
            tool: "shell".into(),
            pointer: "/cwd".into(),
        });
        variants.push(("read-target", m));
        let mut m = baseline.clone();
        m.rules[0].write_set[0] = ResponseTarget::ToolField {
            tool: "shell".into(),
            pointer: "/cwd".into(),
        };
        variants.push(("write-target", m));
        let mut m = baseline.clone();
        m.rules[0].applicability.providers.clear();
        variants.push(("applicability", m));
        let mut m = baseline.clone();
        m.rules[0].policy.fallback_policy = FallbackPolicy::Passthrough;
        variants.push(("failure-policy", m));
        let mut m = baseline.clone();
        m.rules[0].policy.risk_class = RiskClass::ApprovalRequired;
        variants.push(("risk-class", m));
        let mut m = baseline.clone();
        m.rules[0].policy.limits.deadline_ms += 1;
        variants.push(("rule-resource-ceiling", m));
        let mut m = baseline.clone();
        m.rules[0].role = RuleRole::ObserveOriginal;
        m.rules[0].write_set.clear();
        m.rules[0].stages.transformer = None;
        variants.push(("role", m));
        let mut m = baseline.clone();
        m.rules[0].policy.item_kinds.push(ItemKind::Text);
        m.rules[0].read_set.push(ResponseTarget::Text {});
        variants.push(("provider-text-read", m));
        let mut m = baseline.clone();
        m.rules[0].policy.required_project_evidence.push("project/config".into());
        variants.push(("project-evidence", m));
        let mut m = baseline.clone();
        m.limits.deadline_ms += 1;
        variants.push(("resource-ceiling", m));
        for (label, name, scope) in [
            (
                "broker-process",
                CapabilityName::ProcessExecute,
                CapabilityScope::ExecutableDigest {
                    digest: "ab".repeat(32),
                },
            ),
            (
                "catalog",
                CapabilityName::CatalogRead,
                CapabilityScope::CatalogDigest {
                    id: "grammar".into(),
                    digest: "cd".repeat(32),
                },
            ),
            (
                "plaintext",
                CapabilityName::PlaintextRead,
                CapabilityScope::Named {
                    id: "secret".into(),
                },
            ),
            (
                "ambient",
                CapabilityName::ProcessAmbient,
                CapabilityScope::Ambient {
                    facility: AmbientFacility::Clock,
                },
            ),
        ] {
            let mut m = baseline.clone();
            m.capabilities.push(CapabilityRequest {
                name,
                scope,
                required: true,
                reason: "fixture".into(),
            });
            variants.push((label, m));
        }
        for (i, (label, variant)) in variants.iter().enumerate() {
            let candidate = publish(
                &src,
                &registry,
                &publisher,
                &format!("1.1.{i}"),
                variant,
                b"",
            )?;
            writeln!(
                log,
                "signed security dimension {label}: {}",
                candidate.identity()
            )?;
            assert!(
                !same_capabilities(&original, &candidate)?,
                "ignored security dimension {label}"
            );
        }
        let mut broker = baseline.clone();
        broker.rules[0].read_set.push(ResponseTarget::ToolField {
            tool: "shell".into(),
            pointer: "/cwd".into(),
        });
        broker.rules[0].write_set.push(ResponseTarget::ToolField {
            tool: "shell".into(),
            pointer: "/cwd".into(),
        });
        broker.rules[0].applicability.providers.push("anthropic".into());
        broker.rules[0].policy.required_executables.push(ExecutableRequirement {
            catalog_id: "formatter".into(),
            digest: "ef".repeat(32),
            version_range: "^1.0".into(),
        });
        broker.capabilities = vec![
            CapabilityRequest {
                name: CapabilityName::ProcessExecute,
                scope: CapabilityScope::ExecutableDigest {
                    digest: "ab".repeat(32),
                },
                required: false,
                reason: "first reason".into(),
            },
            CapabilityRequest {
                name: CapabilityName::CatalogRead,
                scope: CapabilityScope::CatalogDigest {
                    id: "grammar".into(),
                    digest: "cd".repeat(32),
                },
                required: true,
                reason: "catalog reason".into(),
            },
        ];
        let broker_first = publish(&src, &registry, &publisher, "2.0.0", &broker, b"")?;
        // The public envelope parser must validate typed security metadata too,
        // not rely on the filesystem adapter having parsed the nested manifest.
        let mut envelope = serde_json::to_value(&broker_first.active_proxy_requests()?[0])?;
        let rule_request = envelope["requests"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|r| r["scope"]["kind"] == "rule")
            .unwrap();
        rule_request["scope"]["policy"]["required_executables"][0]["version_range"] =
            serde_json::json!("not-semver");
        assert!(serde_json::from_value::<CapabilityEnvelope>(envelope).is_err());
        let mut reordered = broker.clone();
        reordered.capabilities.reverse();
        reordered.item_kinds.reverse();
        reordered.rules[0].read_set.reverse();
        reordered.rules[0].write_set.reverse();
        reordered.rules[0].applicability.providers.reverse();
        for r in &mut reordered.capabilities {
            r.reason = "changed display reason".into();
        }
        let order_candidate = publish(&src, &registry, &publisher, "2.0.1", &reordered, b"")?;
        assert!(same_capabilities(&broker_first, &order_candidate)?);
        for (i, label) in ["version-range", "requiredness"].into_iter().enumerate() {
            let mut changed_requirement = broker.clone();
            if label == "version-range" {
                changed_requirement.rules[0].policy.required_executables[0].version_range =
                    "^2.0".into();
            } else {
                changed_requirement.capabilities[0].required = true;
            }
            let candidate = publish(
                &src,
                &registry,
                &publisher,
                &format!("2.2.{i}"),
                &changed_requirement,
                b"",
            )?;
            assert!(
                !same_capabilities(&broker_first, &candidate)?,
                "ignored {label}"
            );
        }
        for (i, slot) in [0, 1].into_iter().enumerate() {
            let mut changed_digest = broker.clone();
            match &mut changed_digest.capabilities[slot].scope {
                CapabilityScope::ExecutableDigest { digest }
                | CapabilityScope::CatalogDigest { digest, .. } => *digest = "ef".repeat(32),
                _ => unreachable!(),
            }
            let candidate = publish(
                &src,
                &registry,
                &publisher,
                &format!("2.1.{i}"),
                &changed_digest,
                b"",
            )?;
            assert!(!same_capabilities(&broker_first, &candidate)?);
        }

        let mut pair = baseline.clone();
        let mut second = pair.rules[0].clone();
        second.id = "other".into();
        second.applicability.providers = vec!["anthropic".into()];
        second.write_set = vec![ResponseTarget::ToolField {
            tool: "shell".into(),
            pointer: "/cwd".into(),
        }];
        second.composes_after = vec![pair.rules[0].id.clone()];
        let composition_bytes = b"{\"fixture\":\"pairwise-composition\"}";
        fs::write(src.join("active/composition.json"), composition_bytes)?;
        second.compatibility_fixtures = vec![Resource {
            path: "active/composition.json".into(),
            digest: payload_digest(composition_bytes),
        }];
        pair.rules.push(second);
        let pair_original = publish(&src, &registry, &publisher, "3.0.0", &pair, b"")?;
        let mut swapped = pair.clone();
        let (a, b) = swapped.rules.split_at_mut(1);
        std::mem::swap(&mut a[0].write_set, &mut b[0].write_set);
        let swapped_artifact = publish(&src, &registry, &publisher, "3.0.1", &swapped, b"")?;
        assert!(
            !same_capabilities(&pair_original, &swapped_artifact)?,
            "rule/target association was flattened"
        );
        pair.rules.reverse();
        let reordered_pair = publish(&src, &registry, &publisher, "3.0.2", &pair, b"")?;
        assert!(same_capabilities(&pair_original, &reordered_pair)?);
        fs::write(
            temp.path().join("market/mixed/3.0.0/active/composition.json"),
            b"tampered fixture",
        )?;
        assert!(registry.verify("mixed", "3.0.0").is_err());
        let pair_stage = temp.path().join("captured-composition");
        pair_original.materialize(&pair_stage)?;
        assert_eq!(
            fs::read(pair_stage.join("active/composition.json"))?,
            composition_bytes
        );

        // Public mutable Extension is an audit object, never the signed boundary.
        let mut audit = load_extension(&src)?;
        audit.manifest.active_proxy_plugins.clear();
        audit.manifest.name = "attacker".into();
        fs::write(src.join("active/plugin.toml"), "malformed replacement")?;
        fs::write(src.join("active/plugin.exe"), b"replacement")?;
        let stage = temp.path().join("captured-stage");
        original.materialize(&stage)?;
        assert_eq!(fs::read(stage.join("active/plugin.exe"))?, b"");
        assert_eq!(
            load_extension(&stage)?.content_address(),
            original.identity().content_hash
        );
        assert_eq!(
            original.active_proxy_requests()?[0].subject().extra(),
            "mixed"
        );
        assert_eq!(original.info().active_proxy_plugins[0].manifest, baseline);

        // Captured verified requests survive subsequent registry source replacement.
        let artifact = temp.path().join("market/mixed/1.0.0");
        let portable_path = artifact.join("payload-metadata.toml");
        let portable_before = fs::read_to_string(&portable_path)?;
        let mut portable: toml::Value = toml::from_str(&portable_before)?;
        portable["executables"].as_array_mut().unwrap().clear();
        fs::write(&portable_path, toml::to_string(&portable)?)?;
        let omitted = registry.verify("mixed", "1.0.0").unwrap_err();
        writeln!(log, "signed portable entrypoint omission: {omitted:#}")?;
        assert!(format!("{omitted:#}").contains("omits a declared Active Proxy entrypoint"));
        fs::write(&portable_path, portable_before)?;
        assert_eq!(
            registry.verify("mixed", "1.0.0")?.identity(),
            original.identity()
        );
        fs::write(artifact.join("active/plugin.exe"), b"tamper")?;
        assert!(registry.verify("mixed", "1.0.0").is_err());
        assert_eq!(original.info().active_proxy_plugins[0].manifest, baseline);
        fs::write(artifact.join("active/plugin.exe"), b"")?;
        fs::write(artifact.join("active/data.json"), b"resource tamper")?;
        assert!(registry.verify("mixed", "1.0.0").is_err());
        fs::write(artifact.join("active/data.json"), b"")?;
        let mut tamper = baseline.clone();
        tamper.rules[0].write_set.clear();
        fs::write(
            artifact.join("active/plugin.toml"),
            toml::to_string(&tamper)?,
        )?;
        assert!(registry.verify("mixed", "1.0.0").is_err());
        let replaced_stage = temp.path().join("stage-after-registry-replacement");
        original.materialize(&replaced_stage)?;
        assert_eq!(
            load_extension(&replaced_stage)?.active_proxy_inspection()[0].manifest,
            baseline
        );
        assert_eq!(fs::read(replaced_stage.join("active/plugin.exe"))?, b"");
        Ok(())
    });
}

#[test]
fn test_active_proxy_strict_schema_and_legacy_authority() {
    support::logged("active_proxy_strict_schema", |log| {
        let temp = tempfile::tempdir()?;
        let src = temp.path().join("source");
        let original = source(&src, "1.0.0")?;
        let outer = fs::read_to_string(src.join("extra.toml"))?;
        for invalid in [
            format!("affects_sessions=false\n{outer}"),
            format!("{outer}\n[[active_proxy_plugins]]\nid='corrector'\nmanifest='other.toml'"),
            outer.replace("active/plugin.toml", "../escape.toml"),
            outer.replace("active_proxy_plugins", "unknown_plugins"),
        ] {
            fs::write(src.join("extra.toml"), invalid)?;
            assert!(load_extension(&src).is_err());
        }
        fs::write(src.join("extra.toml"), &outer)?;
        let encoded = toml::to_string(&original)?;
        for invalid in [
            format!("unknown=true\n{encoded}"),
            encoded.replacen("schema_version = 1", "schema_version = 2", 1),
            encoded.replace("tool_call", "opaque_audio"),
            encoded.replace("active/plugin.exe", "../escape.exe"),
            encoded.replace("argv = []", "argv = ['${options.executable}']"),
        ] {
            fs::write(src.join("active/plugin.toml"), &invalid)?;
            let error = load_extension(&src).unwrap_err();
            writeln!(log, "strict rejection: {error}")?;
        }
        fs::write(src.join("active/plugin.toml"), &encoded)?;
        let mut invalid_structures = Vec::new();
        let mut duplicate = original.clone();
        duplicate.rules.push(duplicate.rules[0].clone());
        invalid_structures.push(duplicate);
        let mut duplicate = original.clone();
        duplicate.entrypoints.push(duplicate.entrypoints[0].clone());
        invalid_structures.push(duplicate);
        let mut unsupported = original.clone();
        unsupported.capabilities.push(CapabilityRequest {
            name: CapabilityName::ToolArgumentsWrite,
            scope: CapabilityScope::ToolField {
                tool: "shell".into(),
                pointer: "/hidden".into(),
            },
            required: true,
            reason: "bypass typed write_set".into(),
        });
        invalid_structures.push(unsupported);
        let mut oversized = original.clone();
        oversized.rules[0].policy.limits.memory_bytes = original.limits.memory_bytes + 1;
        invalid_structures.push(oversized);
        for invalid in invalid_structures {
            fs::write(src.join("active/plugin.toml"), toml::to_string(&invalid)?)?;
            assert!(load_extension(&src).is_err());
        }
        fs::write(src.join("active/plugin.toml"), &encoded)?;
        let manifest_only = Extension::from_str(&outer)?;
        assert!(manifest_only.active_proxy_inspection().is_empty());
        assert!(manifest_only.is_privileged() && manifest_only.manifest.affects_sessions());
        let ui = Extension::from_str(
            "name='ui'\nversion='1'\ndescription='d'\n[[ui_plugins]]\npath='ui'",
        )?;
        assert!(ui.is_privileged());
        assert!(!ui.manifest.affects_sessions());
        // Structural cross-platform catalogs are valid, but not install-compatible.
        let mut incompatible = original.clone();
        incompatible.minimum_host_version = "999.0.0".into();
        fs::write(
            src.join("active/plugin.toml"),
            toml::to_string(&incompatible)?,
        )?;
        assert!(!load_extension(&src)?.active_proxy_inspection()[0].host_compatible);

        let registry = Registry::new(temp.path().join("market"));
        let publisher = PublisherIdentity::from_seed("legacy", [82; 32]);
        let verified = publish(&src, &registry, &publisher, "1.0.0", &original, b"")?;
        let path = temp.path().join("market/mixed/1.0.0");
        fs::write(
            path.join("publisher.toml"),
            format!(
                "publisher_id='legacy'\nname='mixed'\nversion='1.0.0'\ncontent_hash='{}'\n",
                verified.identity().content_hash
            ),
        )?;
        fs::write(
            path.join("extra.sig"),
            hex::encode(publisher.sign(verified.identity())),
        )?;
        let legacy = registry.verify("mixed", "1.0.0")?;
        assert_eq!(legacy.authenticated_publisher_id(), None);
        assert_eq!(legacy.info().active_proxy_plugins.len(), 1);
        assert!(legacy.active_proxy_requests().is_err());
        // A genuine v1 signature on an old manifest-only address is not a
        // fallback for newly code-bearing packages, even though v1 itself works.
        let incomplete = Extension::from_str(&outer)?.version_identity();
        fs::write(
            path.join("extra.sig"),
            hex::encode(publisher.sign(&incomplete)),
        )?;
        assert!(registry.verify("mixed", "1.0.0").is_err());

        // Active Proxy alone must select the complete-payload hash and portable
        // execution-intent path. A mixed fixture's UI/readme must not mask this.
        source(&src, "2.0.0")?;
        let mut active_only: toml::Value =
            toml::from_str(&fs::read_to_string(src.join("extra.toml"))?)?;
        for other_part in ["ui_plugins", "plugins", "skills"] {
            active_only.as_table_mut().unwrap().remove(other_part);
        }
        let active_only = toml::to_string(&active_only)?;
        fs::write(src.join("extra.toml"), &active_only)?;
        registry.publish(&load_extension(&src)?, &src, &publisher)?;
        let standalone = registry.verify("mixed", "2.0.0")?;
        assert!(standalone.info().ui_plugins.is_empty());
        assert!(standalone.info().privileged);
        assert!(standalone.info().affects_sessions);
        assert_eq!(standalone.active_proxy_requests()?.len(), 1);
        let standalone_stage = temp.path().join("standalone-stage");
        standalone.materialize(&standalone_stage)?;
        let portable: toml::Value = toml::from_str(&fs::read_to_string(
            standalone_stage.join("payload-metadata.toml"),
        )?)?;
        assert_eq!(
            portable["executables"].as_array().unwrap(),
            &[toml::Value::String("active/plugin.exe".into())]
        );
        assert!(!standalone_stage.join("ui-panel").exists());
        assert!(!standalone_stage.join("skill.md").exists());
        assert_eq!(
            load_extension(&standalone_stage)?.content_address(),
            standalone.identity().content_hash
        );
        Ok(())
    });
}
