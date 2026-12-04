// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The spec's capability-set examples, resolved by the generic layer over the
//! registry the built-in connectors build
//! (`specs/Department-SaaS-Connectors.md` § "Capability sets: families,
//! connectors and tools", "How a set's entry applies", "How this composes
//! with the generic layer", "Entries written before `admitted` existed").
//!
//! No test double is used. The built-in manifests are read through the real
//! embedded catalog, and the registry is the one
//! [`capability_set_registry`] builds from them. Where no built-in manifest
//! runs a capability in a tier yet (`docs.suggest.legal`, `cms.draft.create`,
//! which wait on decisions O and P), a synthetic manifest parsed and
//! validated by the real manifest parser stands in, the same input the
//! server's store would hand the builder.

use std::collections::{BTreeMap, BTreeSet};

use ah_rest_api_contract::{
    CapRef, CapabilityLevel, CapabilityRegistry, Effect, EffectSource, Operation, PolicyCap,
    PolicyContext, PolicyEffects, PolicyRef, Preset, Resolution, effective_effects,
    fill_admitted_on_create, fill_admitted_upgrade, not_admitted, resolve_effect, validate_cap,
    validate_policy,
};

use super::tests::{DOCS, builtin_connectors, catalog, manifest};
use super::*;
use crate::connector_capability::{
    capability_set_registry, capability_set_registry_entries, connector_capability_registry,
    connector_registry_entries,
};

const QB_BILLS: &str = "ledger.read.quickbooks_accounting.quickbooks_bills_list";
const QB: &str = "ledger.read.quickbooks_accounting";
const XERO_INVOICES: &str = "ledger.read.xero_accounting.xero_invoices_list";
const WORDPRESS_PUBLISH: &str = "cms.publish.public.cms_social_publisher.wordpress_posts_publish";
const WEBFLOW_PUBLISH: &str = "cms.publish.public.cms_social_publisher.webflow_items_publish";
const PUBLISHER: &str = "cms.publish.public.cms_social_publisher";

/// A synthetic connector with one `cms.draft.create` tool, standing for the
/// draft tools decision P will move into the write tier.
const DRAFTS_V1: &str = r#"
name = "cms-drafts"
version = "1.0.0"
description = "A synthetic draft connector for the capability-set tests"
categories = ["saas-connector"]

[connector_policy]
department = "marketing"
allowed_egress_hosts = ["drafts.example.test"]
write_gated_tools = [
  { tool = "wordpress.posts.create_draft", capability = "cms.draft.create", artifact_dir = "departments/marketing/outbox/drafts" },
]
"#;

/// The next version of [`DRAFTS_V1`], which adds a second draft tool.
const DRAFTS_V2: &str = r#"
name = "cms-drafts"
version = "1.1.0"
description = "A synthetic draft connector for the capability-set tests"
categories = ["saas-connector"]

[connector_policy]
department = "marketing"
allowed_egress_hosts = ["drafts.example.test"]
write_gated_tools = [
  { tool = "wordpress.posts.create_draft", capability = "cms.draft.create", artifact_dir = "departments/marketing/outbox/drafts" },
  { tool = "webflow.items.create_draft", capability = "cms.draft.create", artifact_dir = "departments/marketing/outbox/drafts" },
]
"#;

fn builtin_registry() -> CapabilityRegistry {
    let (catalog, _cache) = catalog();
    capability_set_registry(builtin_connectors(&catalog)).expect("the built-in set registry")
}

/// The registry of the built-in connectors and `extra`.
fn registry_with<'m>(
    catalog: &'m crate::builtin::BuiltinCatalog,
    extra: &'m ExtensionManifest,
) -> CapabilityRegistry {
    let mut connectors = builtin_connectors(catalog);
    connectors.push(extra);
    capability_set_registry(connectors).expect("registry")
}

fn effects(json: serde_json::Value) -> PolicyEffects {
    serde_json::from_value(json).expect("policy entries")
}

/// `written` as a write creating every entry stores it: `admitted` filled.
fn created(registry: &CapabilityRegistry, json: serde_json::Value) -> PolicyEffects {
    let mut written = effects(json);
    fill_admitted_on_create(
        registry,
        &PolicyEffects::new(),
        &mut written,
        &BTreeSet::new(),
    );
    validate_policy(
        registry,
        PolicyRef {
            preset: Preset::Standard,
            effects: &written,
        },
        &[],
    )
    .expect("a valid policy");
    written
}

fn resolve(
    registry: &CapabilityRegistry,
    written: &PolicyEffects,
    caps: &[CapRef<'_>],
    capability: &str,
) -> Resolution {
    let entry = registry.get(capability).unwrap_or_else(|| panic!("{capability} is registered"));
    let tier = entry.tiers.first().map(String::as_str);
    resolve_effect(
        registry,
        PolicyRef {
            preset: Preset::Standard,
            effects: written,
        },
        caps,
        Operation { capability, tier },
        PolicyContext::Session,
    )
    .expect("a registered capability")
}

fn preset(key: &str) -> EffectSource {
    EffectSource::Preset {
        preset: Preset::Standard,
        key: key.to_string(),
    }
}

/// The builder registers every top-level capability with its members, and
/// every derived capability with its level and set, beside the step
/// capabilities; the earlier builder's output is unchanged.
#[test]
fn the_capability_set_registry_holds_every_set_of_the_builtin_connectors() {
    let (catalog, _cache) = catalog();
    let connectors = builtin_connectors(&catalog);
    let sets = derive_capability_sets(connectors.iter().copied());
    let registry =
        capability_set_registry(connectors.iter().copied()).expect("the built-in set registry");
    let ledger = registry.get("ledger.read").expect("registered");
    assert_eq!(ledger.level, Some(CapabilityLevel::Top));
    assert_eq!(ledger.member_of, None);
    assert_eq!(ledger.members, [QB, "ledger.read.xero_accounting"]);
    assert_eq!(ledger.tiers, ["read_only", "write_gated"]);
    let bills = registry.get(QB_BILLS).expect("registered");
    assert_eq!(bills.level, Some(CapabilityLevel::Tool));
    assert_eq!(bills.member_of.as_deref(), Some(QB));
    assert!(bills.members.is_empty());
    let quickbooks = registry.get(QB).expect("registered");
    assert_eq!(quickbooks.level, Some(CapabilityLevel::Connector));
    assert_eq!(quickbooks.member_of.as_deref(), Some("ledger.read"));
    assert!(quickbooks.members.iter().any(|member| member == QB_BILLS));
    // A top-level capability no installed connector runs is a set with no
    // members, registered with the section's tiers.
    let drafts = registry.get("cms.draft.create").expect("registered");
    assert_eq!(drafts.level, Some(CapabilityLevel::Top));
    assert!(drafts.members.is_empty());
    assert_eq!(drafts.tiers, ["write_gated"]);
    // Every record of the derivation is registered with its structure.
    for record in sets.records() {
        let entry = registry.get(&record.name).expect("registered");
        assert_eq!(entry.level, Some(record.level), "{}", record.name);
        assert_eq!(entry.member_of, record.member_of, "{}", record.name);
        assert_eq!(
            entry.members,
            record.members.iter().cloned().collect::<Vec<_>>(),
            "{}",
            record.name
        );
        assert_eq!(entry.refines, record.refines, "{}", record.name);
    }
    // The step capabilities have no level.
    assert_eq!(registry.get("pay").expect("registered").level, None);
    let entries = capability_set_registry_entries(connectors.iter().copied());
    assert_eq!(
        entries.len(),
        crate::connector_capability::CONNECTOR_CAPABILITIES.len() + sets.derived().count()
    );
    // The earlier builder keeps its output: the connector table alone, with
    // no set structure.
    let legacy = connector_capability_registry(connectors.iter().copied()).expect("registry");
    assert!(legacy.get(QB_BILLS).is_none());
    assert_eq!(
        legacy.get("ledger.read").expect("registered").level,
        None,
        "the earlier builder's entries carry no level"
    );
    assert!(
        connector_registry_entries(connectors.iter().copied())
            .iter()
            .all(|entry| entry.level.is_none() && entry.members.is_empty())
    );
}

/// § "How this composes with the generic layer", "Precedence", and the
/// spec's first exclusion example.
#[test]
fn ledger_read_unattended_with_quickbooks_excluded_runs_xero_reads_alone_and_holds_quickbooks_reads()
 {
    let registry = builtin_registry();
    // Without the exclusion the family's entry settles the write-gated
    // QuickBooks reads as well as the Xero reads.
    let written = created(
        &registry,
        serde_json::json!({ "ledger.read": { "effect": "unattended" } }),
    );
    for member in [QB_BILLS, XERO_INVOICES] {
        let resolution = resolve(&registry, &written, &[], member);
        assert_eq!(resolution.effect, Effect::Unattended, "{member}");
        assert_eq!(resolution.entry_key.as_deref(), Some("ledger.read"));
    }
    let written = created(
        &registry,
        serde_json::json!({ "ledger.read": { "effect": "unattended", "exclude": [QB] } }),
    );
    assert_eq!(
        resolve(&registry, &written, &[], XERO_INVOICES).effect,
        Effect::Unattended
    );
    let quickbooks = resolve(&registry, &written, &[], QB_BILLS);
    assert_eq!(quickbooks.effect, Effect::Approval);
    assert_eq!(quickbooks.source, preset("tier:write_gated"));
}

/// `"cms.publish.public" = "unattended"` with the Webflow tool excluded
/// from the publisher's connector capability: the policy settles a
/// WordPress.com publication, not a Webflow one.
#[test]
fn cms_publish_public_unattended_with_webflow_excluded_settles_wordpress_and_holds_webflow() {
    let registry = builtin_registry();
    let written = created(
        &registry,
        serde_json::json!({
            "cms.publish.public": { "effect": "unattended" },
            PUBLISHER: { "exclude": [WEBFLOW_PUBLISH] }
        }),
    );
    let wordpress = resolve(&registry, &written, &[], WORDPRESS_PUBLISH);
    assert_eq!(wordpress.effect, Effect::Unattended);
    assert_eq!(wordpress.entry_key.as_deref(), Some("cms.publish.public"));
    let webflow = resolve(&registry, &written, &[], WEBFLOW_PUBLISH);
    assert_eq!(webflow.effect, Effect::Approval);
    assert_eq!(webflow.source, preset("tier:write_gated"));
}

/// `"docs.suggest" = "unattended"` and no `docs.suggest.legal` entry: every
/// `docs.suggest.legal` member stays at `approval` under `standard`, by the
/// refinement rule carried down to the members.
#[test]
fn docs_suggest_unattended_leaves_the_docs_suggest_legal_members_at_approval() {
    let (catalog, _cache) = catalog();
    let mut connectors = builtin_connectors(&catalog);
    connectors.retain(|connector| connector.name != "google-workspace-docs");
    let docs = manifest(DOCS);
    connectors.push(&docs);
    let registry = capability_set_registry(connectors).expect("registry");
    let written = created(
        &registry,
        serde_json::json!({ "docs.suggest": { "effect": "unattended" } }),
    );
    let reply = "docs.suggest.google_workspace_docs.gdocs_comments_reply";
    assert_eq!(
        resolve(&registry, &written, &[], reply).effect,
        Effect::Unattended
    );
    for member in [
        "docs.suggest.legal.google_workspace_docs",
        "docs.suggest.legal.google_workspace_docs.gdocs_comments_reply",
        "docs.suggest.legal.google_workspace_docs.gdocs_legal_notes_create",
    ] {
        assert_eq!(
            resolve(&registry, &written, &[], member).effect,
            Effect::Approval,
            "{member}"
        );
    }
}

/// The upgrade fill keeps `"cms.draft.create" = "unattended"` deciding what
/// it decided, and a draft tool added afterwards is not admitted.
#[test]
fn the_upgrade_fill_keeps_every_existing_draft_tool_unattended_and_admits_no_later_one() {
    let (catalog, _cache) = catalog();
    let v1 = manifest(DRAFTS_V1);
    let v2 = manifest(DRAFTS_V2);
    let before_upgrade = registry_with(&catalog, &v1);
    let wordpress = "cms.draft.create.cms_drafts.wordpress_posts_create_draft";
    let webflow = "cms.draft.create.cms_drafts.webflow_items_create_draft";
    // An entry slice 2 stored, with no `admitted`.
    let mut stored = effects(serde_json::json!({ "cms.draft.create": { "effect": "unattended" } }));
    let admitted = fill_admitted_upgrade(&before_upgrade, &mut stored, false);
    assert_eq!(
        admitted.expect("the fill ran"),
        BTreeMap::from([("cms.draft.create".to_string(), vec![wordpress.to_string()])])
    );
    assert_eq!(
        resolve(&before_upgrade, &stored, &[], wordpress).effect,
        Effect::Unattended
    );
    // The connector's next version adds a draft tool: it joins the set, and
    // the entry does not loosen it.
    let after_update = registry_with(&catalog, &v2);
    assert_eq!(
        resolve(&after_update, &stored, &[], wordpress).effect,
        Effect::Unattended
    );
    assert_eq!(
        resolve(&after_update, &stored, &[], webflow).effect,
        Effect::Approval
    );
    assert_eq!(
        not_admitted(
            &after_update,
            "cms.draft.create",
            &stored["cms.draft.create"]
        ),
        [webflow]
    );
    // The upgrade runs once per stored policy: its persisted marker stops a
    // second run, and without it the entry is left as it is.
    assert_eq!(
        fill_admitted_upgrade(&after_update, &mut stored, true),
        None
    );
    assert_eq!(
        fill_admitted_upgrade(&after_update, &mut stored, false),
        Some(BTreeMap::new())
    );
    assert_eq!(
        resolve(&after_update, &stored, &[], webflow).effect,
        Effect::Approval
    );
}

/// The organization cap over the built-in registry: a cap keyed by a set is
/// stricter for a member with its own looser workspace entry; a cap key for a
/// connector capability that is not installed validates and matches
/// nothing; an unknown key still fails the cap closed.
#[test]
fn the_organization_cap_bounds_set_members_and_keeps_keys_of_uninstalled_connectors() {
    let registry = builtin_registry();
    let written = effects(serde_json::json!({ XERO_INVOICES: { "effect": "unattended" } }));
    let org: PolicyCap = serde_json::from_value(serde_json::json!({
        "ledger.read": { "effect": "approval" },
        "ledger.read.netsuite_accounting": { "effect": "denied" },
        "ledger.read.netsuite_accounting.netsuite_bills_list": { "effect": "denied" }
    }))
    .expect("cap entries");
    validate_cap(&registry, &org).expect("the uninstalled connector's keys are kept");
    let caps = [CapRef {
        layer: "org-config",
        entries: &org,
    }];
    let capped = resolve(&registry, &written, &caps, XERO_INVOICES);
    assert_eq!(capped.effect, Effect::Approval);
    assert_eq!(
        capped.source,
        EffectSource::Cap {
            layer: "org-config".into(),
            key: "ledger.read".into()
        }
    );
    let unknown: PolicyCap =
        serde_json::from_value(serde_json::json!({ "ledgers.read.x": { "effect": "approval" } }))
            .expect("cap entries");
    assert!(validate_cap(&registry, &unknown).is_err());
}

/// The effective policy lists every tool capability of the built-in
/// connectors in its tier, which the gateway's copy is keyed by.
#[test]
fn the_effective_effects_list_every_builtin_tool_capability_per_tier() {
    let (catalog, _cache) = catalog();
    let sets = derive_capability_sets(builtin_connectors(&catalog));
    let registry = builtin_registry();
    let empty = PolicyEffects::new();
    let rows = effective_effects(
        &registry,
        PolicyRef {
            preset: Preset::Standard,
            effects: &empty,
        },
        &[],
    );
    for record in sets.records().filter(|record| record.level == CapabilityLevel::Tool) {
        for tier in &record.tiers {
            let row = rows
                .iter()
                .find(|row| {
                    row.capability == record.name && row.tier.as_deref() == Some(tier.token())
                })
                .unwrap_or_else(|| panic!("a row for {} in {}", record.name, tier.token()));
            let expected = match tier {
                crate::connector_capability::ConnectorTier::ReadOnly => Effect::Unattended,
                crate::connector_capability::ConnectorTier::WriteGated => Effect::Approval,
            };
            assert_eq!(row.session.effect, expected, "{}", record.name);
        }
    }
}
