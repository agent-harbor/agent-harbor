// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Structural Active Proxy validation and request derivation from captured
//! values. Audit requests have no publisher authority; only VerifiedArtifact
//! may bind them to account-authenticated signature evidence.

use crate::capability::{
    CapabilityAccess, CapabilityName as N, CapabilityRequest, CapabilityScope as S,
};
pub use ah_domain_types::active_proxy::*;
use anyhow::{Result, ensure};
use std::collections::BTreeSet;

/// Dedicated package protocol supported by this schema, not the frozen UI ABI.
pub const PROTOCOL_VERSION: &str = "1.0.0";

/// Blake3 digest spelling required for packaged executables and resources.
/// This hashes bytes only; authentication still requires a verified whole Extension.
pub fn payload_digest(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

fn request(name: N, scope: S) -> CapabilityRequest {
    CapabilityRequest {
        name,
        scope,
        required: true,
        reason: "Derived from captured Active Proxy metadata".into(),
    }
}

fn target_request(target: &ResponseTarget, write: bool) -> CapabilityRequest {
    match target {
        ResponseTarget::ToolField { tool, pointer } => request(
            if write {
                N::ToolArgumentsWrite
            } else {
                N::ToolArgumentsRead
            },
            S::ToolField {
                tool: tool.clone(),
                pointer: pointer.clone(),
            },
        ),
        ResponseTarget::Text {} => request(
            if write {
                N::ResponseTextWrite
            } else {
                N::ResponseTextRead
            },
            S::ResponseText {},
        ),
    }
}

/// Validate a manifest and derive its complete *requested* envelope without
/// account identity or approval. No filesystem read or option resolution occurs.
pub fn audit_requests(manifest: &ActiveProxyManifest) -> Result<Vec<CapabilityRequest>> {
    manifest.validate_versions().map_err(anyhow::Error::msg)?;
    ensure!(
        !manifest.platforms.is_empty()
            && !manifest.item_kinds.is_empty()
            && !manifest.rules.is_empty(),
        "Active Proxy platforms, item kinds and rules must not be empty"
    );
    let platforms: BTreeSet<_> = manifest.platforms.iter().copied().collect();
    ensure!(
        platforms.len() == manifest.platforms.len(),
        "duplicate Active Proxy platform"
    );
    let entries: BTreeSet<_> = manifest.entrypoints.iter().map(|e| e.platform).collect();
    ensure!(
        entries.len() == manifest.entrypoints.len() && entries == platforms,
        "entrypoints must match supported platforms exactly once"
    );
    ensure!(
        manifest.item_kinds.iter().collect::<BTreeSet<_>>().len() == manifest.item_kinds.len(),
        "duplicate Active Proxy item kind"
    );
    let mut paths = BTreeSet::new();
    for (path, digest) in manifest.entrypoints.iter().map(|e| (&e.path, &e.digest)).chain(
        manifest
            .resources
            .iter()
            .chain(manifest.rules.iter().flat_map(|r| &r.compatibility_fixtures))
            .map(|r| (&r.path, &r.digest)),
    ) {
        crate::payload::validate_path(path)?;
        ensure!(
            paths.insert(path.to_ascii_lowercase()),
            "duplicate Active Proxy payload reference"
        );
        ensure!(
            digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid Active Proxy blake3 digest"
        );
    }
    for entry in &manifest.entrypoints {
        ensure!(
            entry.argv.len() <= 256
                && entry
                    .argv
                    .iter()
                    .all(|arg| arg.len() <= 4096 && !arg.contains('\0') && !arg.contains("${")),
            "Active Proxy argv must be bounded, frozen literals"
        );
    }
    let mut requests = vec![
        request(N::PackagedCodeExecute, S::PackagedCode {}),
        request(
            N::PluginResources,
            S::ResourceBudget {
                limits: manifest.limits.clone(),
                concurrency: manifest.concurrency.clone(),
            },
        ),
    ];
    requests.extend(
        manifest
            .item_kinds
            .iter()
            .map(|item| request(N::ItemRead, S::ItemKind { item: *item })),
    );
    let mut rules = BTreeSet::new();
    for rule in &manifest.rules {
        crate::capability::validate_identifier(&rule.id)?;
        crate::capability::validate_identifier(&rule.revision)?;
        ensure!(rules.insert(&rule.id), "duplicate Active Proxy rule ID");
        ensure!(
            rule.role == RuleRole::Mutate || rule.write_set.is_empty(),
            "only mutators may declare write targets"
        );
        ensure!(
            rule.role != RuleRole::Mutate
                || (rule.deterministic
                    && rule.idempotent
                    && manifest.concurrency.order_independent),
            "mutators must claim deterministic, idempotent, order-independent behavior"
        );
        ensure!(
            rule.policy.risk_class != RiskClass::ObserveOnly
                || matches!(
                    rule.role,
                    RuleRole::ObserveOriginal | RuleRole::ObserveFinal
                ),
            "observe-only risk cannot mutate or validate"
        );
        ensure!(
            !rule.policy.item_kinds.is_empty()
                && rule.policy.item_kinds.iter().all(|k| manifest.item_kinds.contains(k)),
            "rule item kinds must be within plugin item kinds"
        );
        ensure!(
            rule.stages.transformer.is_some() == (rule.role == RuleRole::Mutate),
            "only mutators require a transformer stage"
        );
        for stage in [
            &rule.stages.matcher,
            &rule.stages.validator,
            &rule.stages.output_validator,
        ]
        .into_iter()
        .chain(rule.stages.transformer.iter())
        {
            crate::capability::validate_identifier(stage)?;
        }
        let a = &rule.policy.limits;
        let b = &manifest.limits;
        ensure!(
            a.deadline_ms <= b.deadline_ms
                && a.memory_bytes <= b.memory_bytes
                && a.max_message_bytes <= b.max_message_bytes
                && a.queue_capacity <= b.queue_capacity
                && a.stderr_bytes <= b.stderr_bytes
                && a.restart_budget <= b.restart_budget,
            "rule resource ceilings exceed plugin maximum"
        );
        ensure!(
            rule.composes_after.is_empty() || !rule.compatibility_fixtures.is_empty(),
            "composition requires captured compatibility fixtures"
        );
        for predecessor in &rule.composes_after {
            crate::capability::validate_identifier(predecessor)?;
            ensure!(predecessor != &rule.id, "rule cannot compose after itself");
        }
        requests.push(request(
            N::RuleApply,
            S::Rule {
                id: rule.id.clone(),
                role: rule.role,
                applicability: rule.applicability.clone(),
                read_set: rule.read_set.clone(),
                write_set: rule.write_set.clone(),
                composes_after: rule.composes_after.clone(),
                policy: Box::new(rule.policy.clone()),
            },
        ));
        for (targets, write) in [(&rule.read_set, false), (&rule.write_set, true)] {
            for target in targets {
                let kind = match target {
                    ResponseTarget::ToolField { .. } => ItemKind::ToolCall,
                    ResponseTarget::Text {} => ItemKind::Text,
                };
                ensure!(
                    rule.policy.item_kinds.contains(&kind),
                    "response target requires its declared item kind"
                );
                requests.push(target_request(target, write));
            }
        }
        for path in &rule.policy.required_project_evidence {
            requests.push(request(
                N::ProjectRead,
                S::ProjectSubtree { path: path.clone() },
            ));
        }
        for executable in &rule.policy.required_executables {
            requests.push(request(
                N::ProcessExecute,
                S::ExecutableDigest {
                    digest: executable.digest.clone(),
                },
            ));
        }
    }
    // Response authority is derived from typed rule sets, not a second arbitrary
    // capability path that could silently bypass target ownership validation.
    for capability in &manifest.capabilities {
        ensure!(
            matches!(
                capability.name,
                N::ProjectRead
                    | N::ProjectWrite
                    | N::NetworkConnect
                    | N::SecretUse
                    | N::ProcessExecute
                    | N::CatalogRead
                    | N::PlaintextRead
                    | N::ProcessAmbient
            ),
            "Active Proxy broker capability is not supported"
        );
        requests.push(capability.clone());
    }
    for r in &requests {
        CapabilityAccess::new(r.name, r.scope.clone())?;
    }
    Ok(requests)
}

/// Current build's explicit compatibility check, separate from catalog parsing.
pub fn host_compatible(manifest: &ActiveProxyManifest) -> bool {
    Platform::current().is_some_and(|platform| {
        manifest.compatible_with(platform, env!("CARGO_PKG_VERSION"), PROTOCOL_VERSION)
    })
}
