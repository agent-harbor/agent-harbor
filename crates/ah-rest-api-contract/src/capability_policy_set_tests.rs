// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests of capability sets in the generic layer's resolution
//! (`specs/Department-SaaS-Connectors.md` § "Capability sets: families,
//! connectors and tools", and APR-AREQ7 to APR-AREQ9 of
//! `specs/Interactive-Login-Requests.md`).
//!
//! No test double is used: every function under test is pure. The registry is
//! built by hand with the names of the built-in connectors (`ledger.read`
//! over QuickBooks and Xero, `docs.suggest` and its refinement
//! `docs.suggest.legal`, `payments.refund` over Stripe), because this crate
//! cannot read the connector manifests; `ah-extensions` repeats the spec's
//! examples over the registry its real manifests build.

use super::*;
use crate::approvals::PeriodCap;
use Effect::{Approval, Denied, Unattended};

const QB: &str = "ledger.read.quickbooks_accounting";
const QB_BILLS: &str = "ledger.read.quickbooks_accounting.quickbooks_bills_list";
const XERO: &str = "ledger.read.xero_accounting";
const XERO_INVOICES: &str = "ledger.read.xero_accounting.xero_invoices_list";
const XERO_CONNECTIONS: &str = "ledger.read.xero_accounting.xero_connections_list";
const SUGGEST_GWD: &str = "docs.suggest.google_workspace_docs";
const SUGGEST_REPLY: &str = "docs.suggest.google_workspace_docs.gdocs_comments_reply";
const LEGAL_GWD: &str = "docs.suggest.legal.google_workspace_docs";
const LEGAL_REPLY: &str = "docs.suggest.legal.google_workspace_docs.gdocs_comments_reply";
const REFUND_STRIPE: &str = "payments.refund.stripe_finance";
const REFUND_TOOL: &str = "payments.refund.stripe_finance.stripe_refunds_create";

/// One registry entry of the hand-built set registry.
#[allow(clippy::too_many_arguments)]
fn node(
    name: &str,
    level: CapabilityLevel,
    member_of: Option<&str>,
    members: &[&str],
    class: CapabilityClass,
    bundle: RequestCategory,
    tiers: &[&str],
    refines: Option<&str>,
    has_trigger_operation: bool,
) -> RegistryEntry {
    RegistryEntry {
        name: name.to_string(),
        family: family_of(name).to_string(),
        class,
        bundle,
        refines: refines.map(str::to_string),
        default_cancel_window_seconds: class.default_cancel_window_seconds(),
        limit_fields: if class == CapabilityClass::Spend {
            vec![LimitField::Amount]
        } else {
            Vec::new()
        },
        tiers: tiers.iter().map(|tier| tier.to_string()).collect(),
        has_trigger_operation,
        level: Some(level),
        member_of: member_of.map(str::to_string),
        members: members.iter().map(|member| member.to_string()).collect(),
    }
}

/// The entries of the set registry: `ledger.read` over QuickBooks (held
/// reads) and Xero (session reads and a webhook dispatch), `docs.suggest` and
/// `docs.suggest.legal` over Google Docs with the member-mapped refinements,
/// and `payments.refund` over Stripe.
fn set_entries() -> Vec<RegistryEntry> {
    use CapabilityClass::{Outward, Read, Spend};
    use CapabilityLevel::{Connector, Tool, Top};
    let spend = RequestCategory::SpendApprove;
    let publication = RequestCategory::PublicationApprove;
    let legal = RequestCategory::LegalApprove;
    let both = ["read_only", "write_gated"];
    vec![
        node(
            "ledger.read",
            Top,
            None,
            &[QB, XERO],
            Read,
            spend,
            &both,
            None,
            true,
        ),
        node(
            QB,
            Connector,
            Some("ledger.read"),
            &[QB_BILLS],
            Read,
            spend,
            &["write_gated"],
            None,
            false,
        ),
        node(
            QB_BILLS,
            Tool,
            Some(QB),
            &[],
            Read,
            spend,
            &["write_gated"],
            None,
            false,
        ),
        node(
            XERO,
            Connector,
            Some("ledger.read"),
            &[XERO_CONNECTIONS, XERO_INVOICES],
            Read,
            spend,
            &["read_only"],
            None,
            true,
        ),
        node(
            XERO_INVOICES,
            Tool,
            Some(XERO),
            &[],
            Read,
            spend,
            &["read_only"],
            None,
            false,
        ),
        node(
            XERO_CONNECTIONS,
            Tool,
            Some(XERO),
            &[],
            Read,
            spend,
            &["read_only"],
            None,
            false,
        ),
        node(
            "docs.suggest",
            Top,
            None,
            &[SUGGEST_GWD],
            Outward,
            publication,
            &["write_gated"],
            None,
            false,
        ),
        node(
            SUGGEST_GWD,
            Connector,
            Some("docs.suggest"),
            &[SUGGEST_REPLY],
            Outward,
            publication,
            &["write_gated"],
            None,
            false,
        ),
        node(
            SUGGEST_REPLY,
            Tool,
            Some(SUGGEST_GWD),
            &[],
            Outward,
            publication,
            &["write_gated"],
            None,
            false,
        ),
        node(
            "docs.suggest.legal",
            Top,
            None,
            &[LEGAL_GWD],
            Outward,
            legal,
            &["write_gated"],
            Some("docs.suggest"),
            false,
        ),
        node(
            LEGAL_GWD,
            Connector,
            Some("docs.suggest.legal"),
            &[LEGAL_REPLY],
            Outward,
            legal,
            &["write_gated"],
            Some(SUGGEST_GWD),
            false,
        ),
        node(
            LEGAL_REPLY,
            Tool,
            Some(LEGAL_GWD),
            &[],
            Outward,
            legal,
            &["write_gated"],
            Some(SUGGEST_REPLY),
            false,
        ),
        node(
            "payments.refund",
            Top,
            None,
            &[REFUND_STRIPE],
            Spend,
            spend,
            &["write_gated"],
            None,
            false,
        ),
        node(
            REFUND_STRIPE,
            Connector,
            Some("payments.refund"),
            &[REFUND_TOOL],
            Spend,
            spend,
            &["write_gated"],
            None,
            false,
        ),
        node(
            REFUND_TOOL,
            Tool,
            Some(REFUND_STRIPE),
            &[],
            Spend,
            spend,
            &["write_gated"],
            None,
            false,
        ),
    ]
}

fn set_registry() -> CapabilityRegistry {
    CapabilityRegistry::steps().with(set_entries()).expect("a valid set registry")
}

/// A workspace policy's entries from JSON, as the REST routes accept them.
fn effects(json: serde_json::Value) -> PolicyEffects {
    serde_json::from_value(json).expect("policy entries")
}

/// An organization cap's entries from JSON.
fn cap_entries(json: serde_json::Value) -> PolicyCap {
    serde_json::from_value(json).expect("cap entries")
}

/// Every operation's capability of every set, which an entry written with no
/// set in mind would be filled with.
fn all_admitted() -> serde_json::Value {
    serde_json::json!([
        QB_BILLS,
        XERO,
        XERO_INVOICES,
        XERO_CONNECTIONS,
        SUGGEST_REPLY,
        LEGAL_REPLY,
        REFUND_TOOL
    ])
}

fn resolve_in(
    registry: &CapabilityRegistry,
    preset: Preset,
    written: &PolicyEffects,
    caps: &[CapRef<'_>],
    capability: &str,
    context: PolicyContext,
) -> Resolution {
    let entry = registry.get(capability).expect("a registered capability");
    let tier = entry.tiers.first().map(String::as_str);
    resolve_effect(
        registry,
        PolicyRef {
            preset,
            effects: written,
        },
        caps,
        Operation { capability, tier },
        context,
    )
    .expect("a known capability")
}

/// The session-context resolution under `standard` and no cap.
fn session(written: &PolicyEffects, capability: &str) -> Resolution {
    resolve_in(
        &set_registry(),
        Preset::Standard,
        written,
        &[],
        capability,
        PolicyContext::Session,
    )
}

fn entry_source(key: &str) -> EffectSource {
    EffectSource::Entry {
        key: key.to_string(),
    }
}

fn preset_source(key: &str) -> EffectSource {
    EffectSource::Preset {
        preset: Preset::Standard,
        key: key.to_string(),
    }
}

// =============================================================================
// 1. The registry knows the sets
// =============================================================================

#[test]
fn the_registry_holds_the_set_structure_and_each_members_containing_sets() {
    let registry = set_registry();
    let top = registry.get("ledger.read").expect("registered");
    assert!(top.is_set());
    assert_eq!(top.level, Some(CapabilityLevel::Top));
    assert_eq!(top.members, [QB, XERO]);
    assert!(top.containing_sets().is_empty());
    let xero = registry.get(XERO).expect("registered");
    assert!(xero.is_set());
    assert_eq!(xero.containing_sets(), [("ledger.read", XERO)]);
    let invoices = registry.get(XERO_INVOICES).expect("registered");
    assert!(!invoices.is_set());
    assert_eq!(
        invoices.containing_sets(),
        [(XERO, XERO_INVOICES), ("ledger.read", XERO)]
    );
    // A three-segment top level keeps its whole name.
    assert_eq!(
        registry.get(LEGAL_REPLY).expect("registered").containing_sets(),
        [(LEGAL_GWD, LEGAL_REPLY), ("docs.suggest.legal", LEGAL_GWD)]
    );
    // A step capability has no level and is in no set.
    let pay = registry.get("pay").expect("registered");
    assert_eq!(pay.level, None);
    assert!(!pay.is_set());
    assert!(pay.containing_sets().is_empty());
}

#[test]
fn the_registry_refuses_a_set_structure_that_does_not_hold_together() {
    let with_changed = |name: &str, change: &dyn Fn(&mut RegistryEntry)| {
        let mut entries = set_entries();
        let entry = entries.iter_mut().find(|entry| entry.name == name).expect("an entry");
        change(entry);
        CapabilityRegistry::steps().with(entries)
    };
    let refused = |name: &str, change: &dyn Fn(&mut RegistryEntry), expect: &str| {
        let why = with_changed(name, change).expect_err(name);
        assert!(why.contains(expect), "{name}: {why}");
    };
    // A member whose set does not exist.
    refused(
        XERO_INVOICES,
        &|entry| entry.member_of = Some("ledger.read.nowhere".into()),
        XERO_INVOICES,
    );
    // A member its set does not list.
    refused(
        XERO,
        &|entry| entry.members.retain(|member| member != XERO_INVOICES),
        XERO_INVOICES,
    );
    // A set that lists a member which names another set.
    refused(
        "docs.suggest",
        &|entry| entry.members.push(LEGAL_GWD.into()),
        LEGAL_GWD,
    );
    // A connector capability of another level's set.
    refused(
        XERO_INVOICES,
        &|entry| entry.level = Some(CapabilityLevel::Connector),
        XERO_INVOICES,
    );
    // A member that is not its set's name and one more segment.
    let mut entries = set_entries();
    for entry in &mut entries {
        if entry.name == "ledger.read" {
            entry.members.push("ledger.read.xero.extra".into());
        }
    }
    entries.push(node(
        "ledger.read.xero.extra",
        CapabilityLevel::Connector,
        Some("ledger.read"),
        &[],
        CapabilityClass::Read,
        RequestCategory::SpendApprove,
        &["read_only"],
        None,
        false,
    ));
    let why = CapabilityRegistry::steps().with(entries).expect_err("two segments");
    assert!(why.contains("ledger.read.xero.extra"), "{why}");
    // A member of another class or bundle than its set.
    refused(
        XERO_INVOICES,
        &|entry| entry.class = CapabilityClass::Local,
        XERO_INVOICES,
    );
    refused(
        XERO_INVOICES,
        &|entry| entry.bundle = RequestCategory::LegalApprove,
        XERO_INVOICES,
    );
    // A tool capability with members, and a top-level one in a set.
    refused(
        XERO_INVOICES,
        &|entry| entry.members.push(XERO_CONNECTIONS.into()),
        XERO_INVOICES,
    );
    refused(
        "ledger.read",
        &|entry| entry.member_of = Some("ledger".into()),
        "ledger.read",
    );
    // An entry with no level takes no set structure.
    let mut entries = set_entries();
    entries.push(RegistryEntry {
        members: vec![XERO_INVOICES.into()],
        ..RegistryEntry::for_step(Capability::Pay)
    });
    let mut pay = entries.pop().expect("pushed");
    pay.name = "pay.extra".into();
    pay.family = "pay".into();
    entries.push(pay);
    let why = CapabilityRegistry::steps().with(entries).expect_err("no level");
    assert!(why.contains("pay.extra"), "{why}");
}

#[test]
fn a_registry_entry_serialises_level_member_of_and_members_in_camel_case() {
    let registry = set_registry();
    let tool =
        serde_json::to_value(registry.get(XERO_INVOICES).expect("registered")).expect("serialises");
    assert_eq!(tool["level"], "tool");
    assert_eq!(tool["memberOf"], XERO);
    assert!(tool.get("members").is_none(), "{tool}");
    let top =
        serde_json::to_value(registry.get("ledger.read").expect("registered")).expect("serialises");
    assert_eq!(top["level"], "top");
    assert!(top.get("memberOf").is_none(), "{top}");
    assert_eq!(top["members"], serde_json::json!([QB, XERO]));
    // A step capability serialises as before.
    let pay = serde_json::to_value(registry.get("pay").expect("registered")).expect("serialises");
    for field in ["level", "memberOf", "members"] {
        assert!(pay.get(field).is_none(), "{field}: {pay}");
    }
    let back: RegistryEntry = serde_json::from_value(tool).expect("deserialises");
    assert_eq!(&back, registry.get(XERO_INVOICES).expect("registered"));
}

// =============================================================================
// 3. Resolution of a member
// =============================================================================

#[test]
fn a_sets_entry_decides_a_member_with_no_entry_of_its_own_and_names_itself() {
    let written = effects(serde_json::json!({
        "ledger.read": { "effect": "unattended", "admitted": all_admitted() }
    }));
    // The QuickBooks reads are write-gated: the set's entry settles them.
    for member in [QB_BILLS, XERO_INVOICES, XERO] {
        let resolution = session(&written, member);
        assert_eq!(resolution.effect, Unattended, "{member}");
        assert_eq!(resolution.source, entry_source("ledger.read"), "{member}");
        assert_eq!(
            resolution.entry_key.as_deref(),
            Some("ledger.read"),
            "{member}"
        );
    }
    // The innermost set's entry decides before the outer one.
    let written = effects(serde_json::json!({
        "ledger.read": { "effect": "unattended", "admitted": all_admitted() },
        XERO: { "effect": "denied", "admitted": all_admitted() }
    }));
    assert_eq!(session(&written, XERO_INVOICES).effect, Denied);
    assert_eq!(session(&written, XERO_INVOICES).source, entry_source(XERO));
    assert_eq!(session(&written, QB_BILLS).effect, Unattended);
}

#[test]
fn ledger_read_unattended_with_quickbooks_excluded_settles_xero_reads_and_not_quickbooks_reads() {
    let written = effects(serde_json::json!({
        "ledger.read": {
            "effect": "unattended",
            "exclude": [QB],
            "admitted": [XERO, XERO_INVOICES, XERO_CONNECTIONS]
        }
    }));
    assert_eq!(session(&written, XERO_INVOICES).effect, Unattended);
    assert_eq!(
        session(&written, XERO_INVOICES).source,
        entry_source("ledger.read")
    );
    // QuickBooks falls to the shorthands and the preset: `standard` holds a
    // write-gated read.
    let quickbooks = session(&written, QB_BILLS);
    assert_eq!(quickbooks.effect, Approval);
    assert_eq!(quickbooks.source, preset_source("tier:write_gated"));
    assert_eq!(quickbooks.entry_key, None);
    // Under `unattended-reads` it would run alone, through `class:read`, not
    // through the set that excluded it.
    let reads = resolve_in(
        &set_registry(),
        Preset::UnattendedReads,
        &written,
        &[],
        QB_BILLS,
        PolicyContext::Session,
    );
    assert_eq!(reads.effect, Unattended);
    assert_eq!(
        reads.source,
        EffectSource::Preset {
            preset: Preset::UnattendedReads,
            key: "class:read".into()
        }
    );
    // And a denying shorthand of the admin applies to it.
    let mut with_shorthand = written.clone();
    with_shorthand.insert("bundle:spend.approve".into(), PolicyEntry::effect(Denied));
    assert_eq!(session(&with_shorthand, QB_BILLS).effect, Denied);
    assert_eq!(session(&with_shorthand, XERO_INVOICES).effect, Unattended);
}

/// The JSON example of § "Excluding members", both entries.
#[test]
fn the_specs_exclude_example_applies_both_entries() {
    let mut written = effects(serde_json::json!({
        "ledger.read": {
            "session": "unattended",
            "exclude": ["ledger.read.quickbooks_accounting"]
        },
        "ledger.read.xero_accounting": {
            "session": "approval",
            "exclude": ["ledger.read.xero_accounting.xero_connections_list"]
        }
    }));
    assert_eq!(
        written["ledger.read"].exclude.as_deref(),
        Some(&[QB.to_string()][..])
    );
    // The two entries are created by one write, which fills `admitted`.
    let filled = fill_admitted_on_create(
        &set_registry(),
        &PolicyEffects::new(),
        &mut written,
        &BTreeSet::new(),
    );
    assert_eq!(
        filled["ledger.read"],
        [XERO, XERO_CONNECTIONS, XERO_INVOICES]
    );
    assert_eq!(filled[XERO], [XERO, XERO_INVOICES]);
    validate_policy(
        &set_registry(),
        PolicyRef {
            preset: Preset::Standard,
            effects: &written,
        },
        &[],
    )
    .expect("the spec's example is a valid policy");
    // The Xero connector's entry decides its invoices read.
    let invoices = session(&written, XERO_INVOICES);
    assert_eq!(invoices.effect, Approval);
    assert_eq!(invoices.source, entry_source(XERO));
    // The tool the connector's entry excludes takes neither that entry nor
    // the family's: `standard` runs a session read alone.
    let connections = session(&written, XERO_CONNECTIONS);
    assert_eq!(connections.effect, Unattended);
    assert_eq!(connections.source, preset_source("tier:read_only"));
    // QuickBooks is excluded from the family.
    assert_eq!(
        session(&written, QB_BILLS).source,
        preset_source("tier:write_gated")
    );
    // Xero's webhook dispatch is the connector capability itself: its own
    // entry decides it in the session context, and in the trigger context
    // (which neither entry sets) it falls through to the preset.
    assert_eq!(session(&written, XERO).effect, Approval);
    let trigger = resolve_in(
        &set_registry(),
        Preset::Standard,
        &written,
        &[],
        XERO,
        PolicyContext::Trigger,
    );
    assert_eq!(trigger.effect, Unattended);
    assert_eq!(trigger.source, preset_source("tier:read_only"));
}

#[test]
fn a_member_not_admitted_is_not_loosened_by_its_sets_entry_but_is_tightened_at_once() {
    // QuickBooks joined after the entry was written: not admitted.
    let written = effects(serde_json::json!({
        "ledger.read": {
            "effect": "unattended",
            "admitted": [XERO, XERO_INVOICES, XERO_CONNECTIONS]
        }
    }));
    let quickbooks = session(&written, QB_BILLS);
    assert_eq!(quickbooks.effect, Approval);
    assert_eq!(quickbooks.source, preset_source("tier:write_gated"));
    // A session read not admitted is unattended either way; the entry that
    // was found is named, so its limits govern the step.
    let mut xero_late = written.clone();
    xero_late.get_mut("ledger.read").expect("entry").admitted = Some(vec![QB_BILLS.into()]);
    let late = session(&xero_late, XERO_INVOICES);
    assert_eq!(late.effect, Unattended);
    assert_eq!(late.entry_key.as_deref(), Some("ledger.read"));
    // A stricter entry applies at once, admitted or not.
    let written = effects(serde_json::json!({
        "ledger.read": { "effect": "denied", "admitted": [] }
    }));
    let denied = session(&written, QB_BILLS);
    assert_eq!(denied.effect, Denied);
    assert_eq!(denied.source, entry_source("ledger.read"));
    // An entry with no `admitted` admits nothing.
    let written = effects(serde_json::json!({ "ledger.read": { "effect": "unattended" } }));
    assert_eq!(session(&written, QB_BILLS).effect, Approval);
    // Step 3 continues the walk above the entry: the connector's entry does
    // not admit the tool, so the family's stricter entry applies.
    let written = effects(serde_json::json!({
        XERO: { "effect": "unattended", "admitted": [] },
        "ledger.read": { "effect": "denied", "admitted": all_admitted() }
    }));
    let stricter = session(&written, XERO_INVOICES);
    assert_eq!(stricter.effect, Denied);
    assert_eq!(stricter.source, entry_source("ledger.read"));
    // ...and a looser family entry leaves the connector's entry in force.
    let written = effects(serde_json::json!({
        XERO: { "effect": "approval", "admitted": [] },
        "ledger.read": { "effect": "unattended", "admitted": all_admitted() }
    }));
    let held = session(&written, XERO_INVOICES);
    assert_eq!(held.effect, Approval);
    assert_eq!(held.source, entry_source(XERO));
}

#[test]
fn docs_suggest_unattended_leaves_every_docs_suggest_legal_member_at_approval_under_standard() {
    let written = effects(serde_json::json!({
        "docs.suggest": { "effect": "unattended", "admitted": all_admitted() }
    }));
    assert_eq!(session(&written, SUGGEST_REPLY).effect, Unattended);
    for member in [LEGAL_GWD, LEGAL_REPLY] {
        let resolution = session(&written, member);
        assert_eq!(resolution.effect, Approval, "{member}");
        assert_eq!(
            resolution.source,
            preset_source("tier:write_gated"),
            "{member}"
        );
    }
    // The refinement carries down: a stricter docs.suggest member makes the
    // legal member as strict.
    let written = effects(serde_json::json!({
        "docs.suggest": { "effect": "denied", "admitted": all_admitted() },
        "*": { "effect": "unattended" }
    }));
    let legal = session(&written, LEGAL_REPLY);
    assert_eq!(legal.effect, Denied);
    assert_eq!(
        legal.source,
        EffectSource::Refines {
            capability: SUGGEST_REPLY.into(),
            from: Box::new(entry_source("docs.suggest")),
        }
    );
    // A set's entry for the refinement decides its members without the
    // refinement rule (membership is not refinement).
    let written = effects(serde_json::json!({
        "docs.suggest": { "effect": "denied", "admitted": all_admitted() },
        "docs.suggest.legal": { "effect": "unattended", "admitted": all_admitted() }
    }));
    assert_eq!(session(&written, LEGAL_REPLY).effect, Unattended);
}

#[test]
fn an_excluded_member_that_refines_another_takes_no_looser_than_the_member_it_refines() {
    let written = effects(serde_json::json!({
        "docs.suggest": { "effect": "denied", "admitted": all_admitted() },
        "docs.suggest.legal": {
            "effect": "unattended",
            "exclude": [LEGAL_GWD],
            "admitted": all_admitted()
        },
        "*": { "effect": "unattended" }
    }));
    let excluded = session(&written, LEGAL_REPLY);
    assert_eq!(excluded.effect, Denied);
    assert!(
        matches!(excluded.source, EffectSource::Refines { ref capability, .. } if capability == SUGGEST_REPLY),
        "{:?}",
        excluded.source
    );
    // The excluded connector capability itself refines the matching member.
    assert_eq!(session(&written, LEGAL_GWD).effect, Denied);
    // Excluded and refining something looser: its own rules 2 to 5 decide.
    let written = effects(serde_json::json!({
        "docs.suggest": { "effect": "unattended", "admitted": all_admitted() },
        "docs.suggest.legal": {
            "effect": "unattended",
            "exclude": [LEGAL_GWD],
            "admitted": all_admitted()
        }
    }));
    assert_eq!(session(&written, LEGAL_REPLY).effect, Approval);
}

#[test]
fn a_sets_entry_beats_every_shorthand_tier_read_only_included() {
    let written = effects(serde_json::json!({
        "ledger.read": { "effect": "approval", "admitted": all_admitted() },
        "tier:read_only": { "effect": "unattended" },
        "class:read": { "effect": "unattended" },
        "*": { "effect": "unattended" }
    }));
    let xero = session(&written, XERO_INVOICES);
    assert_eq!(xero.effect, Approval);
    assert_eq!(xero.source, entry_source("ledger.read"));
    // A looser set entry beats a stricter shorthand as well.
    let written = effects(serde_json::json!({
        "ledger.read": { "effect": "unattended", "admitted": all_admitted() },
        "tier:write_gated": { "effect": "denied" }
    }));
    assert_eq!(session(&written, QB_BILLS).effect, Unattended);
}

#[test]
fn a_members_own_entry_looser_than_its_sets_wins() {
    let written = effects(serde_json::json!({
        "ledger.read": { "effect": "denied", "admitted": all_admitted() },
        XERO_INVOICES: { "effect": "unattended" }
    }));
    let own = session(&written, XERO_INVOICES);
    assert_eq!(own.effect, Unattended);
    assert_eq!(own.source, entry_source(XERO_INVOICES));
    assert_eq!(session(&written, XERO_CONNECTIONS).effect, Denied);
    // A stricter own entry wins too.
    let written = effects(serde_json::json!({
        "ledger.read": { "effect": "unattended", "admitted": all_admitted() },
        QB_BILLS: { "effect": "denied" }
    }));
    assert_eq!(session(&written, QB_BILLS).effect, Denied);
}

#[test]
fn an_entry_that_does_not_set_the_context_is_passed_over_in_the_walk() {
    let written = effects(serde_json::json!({
        XERO_INVOICES: { "trigger": "denied" },
        XERO: { "trigger": "denied", "admitted": all_admitted() },
        "ledger.read": { "session": "approval", "admitted": all_admitted() }
    }));
    let resolution = session(&written, XERO_INVOICES);
    assert_eq!(resolution.effect, Approval);
    assert_eq!(resolution.source, entry_source("ledger.read"));
    // An exclusion stops the walk whether or not that entry sets the context.
    let written = effects(serde_json::json!({
        XERO: { "exclude": [XERO_INVOICES] },
        "ledger.read": { "effect": "denied", "admitted": all_admitted() }
    }));
    let excluded = session(&written, XERO_INVOICES);
    assert_eq!(excluded.effect, Unattended);
    assert_eq!(excluded.source, preset_source("tier:read_only"));
    assert_eq!(session(&written, XERO_CONNECTIONS).effect, Denied);
}

#[test]
fn a_spend_sets_entry_decides_its_members_within_its_own_limits() {
    let registry = set_registry();
    let caps_in = |currency: &str| {
        serde_json::json!({
            "maxPerStepMinor": 10_000,
            "periodCap": { "maxMinor": 100_000, "windowSeconds": 86_400 },
            "currency": currency
        })
    };
    let written = effects(serde_json::json!({
        "payments.refund": {
            "effect": "unattended",
            "admitted": [REFUND_TOOL],
            "limits": caps_in("USD")
        }
    }));
    let refund = resolve_in(
        &registry,
        Preset::Standard,
        &written,
        &[],
        REFUND_TOOL,
        PolicyContext::Session,
    );
    assert_eq!(refund.effect, Unattended);
    assert_eq!(refund.entry_key.as_deref(), Some("payments.refund"));
    validate_policy(
        &registry,
        PolicyRef {
            preset: Preset::Standard,
            effects: &written,
        },
        &[],
    )
    .expect("the set's entry carries both caps");
    // Without the caps the write is refused, naming the member and the key.
    let written = effects(serde_json::json!({
        "payments.refund": { "effect": "unattended", "admitted": [REFUND_TOOL] }
    }));
    let why = validate_policy(
        &registry,
        PolicyRef {
            preset: Preset::Standard,
            effects: &written,
        },
        &[],
    )
    .expect_err("uncapped spend");
    assert!(
        why.contains("payments.refund") && why.contains("spend"),
        "{why}"
    );
}

// =============================================================================
// 4. Entry fields
// =============================================================================

fn validate(written: &PolicyEffects) -> Result<(), String> {
    validate_policy(
        &set_registry(),
        PolicyRef {
            preset: Preset::Standard,
            effects: written,
        },
        &[],
    )
}

#[test]
fn exclude_and_admitted_are_refused_on_a_key_that_is_not_a_capability_set() {
    for key in [XERO_INVOICES, "pay", "class:read", "family:ledger", "*"] {
        for field in ["exclude", "admitted"] {
            let written = effects(serde_json::json!({
                key: { "effect": "approval", field: [XERO_INVOICES] }
            }));
            let why = validate(&written).expect_err(key);
            assert!(
                why.contains(key) && why.contains(field),
                "{key} {field}: {why}"
            );
        }
    }
}

#[test]
fn an_exclude_must_name_a_direct_member_of_the_set() {
    // A tool capability is not a direct member of the family.
    for (key, member) in [
        ("ledger.read", XERO_INVOICES),
        ("ledger.read", SUGGEST_GWD),
        (XERO, QB_BILLS),
        (XERO, XERO),
        ("ledger.read", "ledger.read.mercury_brex_treasury"),
    ] {
        let written = effects(serde_json::json!({
            key: { "effect": "approval", "exclude": [member] }
        }));
        let why = validate(&written).expect_err(member);
        assert!(why.contains(key) && why.contains(member), "{why}");
    }
    let written = effects(serde_json::json!({
        "ledger.read": { "effect": "approval", "exclude": [QB, XERO] },
        XERO: { "effect": "approval", "exclude": [XERO_CONNECTIONS] }
    }));
    validate(&written).expect("direct members");
}

#[test]
fn an_admitted_must_name_one_of_the_sets_operations_capabilities() {
    // A connector capability with no webhook dispatch is a member, but none
    // of the set's operations has it.
    for (key, member) in [
        ("ledger.read", QB),
        ("ledger.read", SUGGEST_REPLY),
        ("ledger.read", "ledger.read"),
        (XERO, QB_BILLS),
        (
            "ledger.read",
            "ledger.read.mercury_brex_treasury.mercury_accounts_list",
        ),
    ] {
        let written = effects(serde_json::json!({
            key: { "effect": "approval", "admitted": [member] }
        }));
        let why = validate(&written).expect_err(member);
        assert!(why.contains(key) && why.contains(member), "{why}");
    }
    // Tool capabilities, a webhook dispatch's connector capability (on the
    // family and on the connector itself), and an excluded member, which
    // the exclusion overrides.
    let written = effects(serde_json::json!({
        "ledger.read": {
            "effect": "approval",
            "exclude": [QB],
            "admitted": [QB_BILLS, XERO, XERO_INVOICES]
        },
        XERO: { "effect": "approval", "admitted": [XERO, XERO_CONNECTIONS] }
    }));
    validate(&written).expect("operations' capabilities of the sets");
}

#[test]
fn an_entry_may_carry_exclude_without_an_effect() {
    let written = effects(serde_json::json!({ "ledger.read": { "exclude": [QB] } }));
    validate(&written).expect("an entry that only excludes");
    // An entry with neither an effect nor an exclusion still sets nothing.
    for json in [
        serde_json::json!({ "ledger.read": {} }),
        serde_json::json!({ "ledger.read": { "admitted": [QB_BILLS] } }),
        serde_json::json!({ "ledger.read": { "exclude": [] } }),
    ] {
        let why = validate(&effects(json.clone())).expect_err("sets nothing");
        assert!(why.contains("sets no effect"), "{json}: {why}");
    }
    // An exclusion round-trips as written.
    let entry = &effects(serde_json::json!({ "ledger.read": { "exclude": [QB] } }))["ledger.read"];
    assert_eq!(
        serde_json::to_value(entry).expect("serialises"),
        serde_json::json!({ "exclude": [QB] })
    );
}

#[test]
fn a_write_keeps_entries_and_names_of_a_connector_that_is_no_longer_installed() {
    let registry = set_registry();
    let gone_connector = "ledger.read.mercury_brex_treasury";
    let gone_tool = "ledger.read.mercury_brex_treasury.mercury_accounts_list";
    let before = effects(serde_json::json!({
        gone_connector: { "effect": "denied" },
        "ledger.read": {
            "effect": "unattended",
            "exclude": [gone_connector],
            "admitted": [gone_tool, XERO_INVOICES]
        }
    }));
    let check = |after: &PolicyEffects| {
        validate_policy_write(
            &registry,
            &before,
            PolicyRef {
                preset: Preset::Standard,
                effects: after,
            },
            &[],
        )
    };
    // A write that keeps them, and changes another entry, is accepted.
    let mut after = before.clone();
    after.insert("pay".into(), PolicyEntry::effect(Approval));
    check(&after).expect("kept entries and names");
    // The kept names match nothing.
    assert_eq!(session(&after, XERO_INVOICES).effect, Unattended);
    // A write may change a kept entry, tightening or loosening it, or
    // delete it: only creating one is refused (§ "When the store changes").
    for effect in [Approval, Unattended] {
        let mut changed = before.clone();
        changed.insert(gone_connector.into(), PolicyEntry::effect(effect));
        check(&changed).unwrap_or_else(|why| panic!("changed to {effect}: {why}"));
    }
    let mut deleted = before.clone();
    deleted.remove(gone_connector);
    check(&deleted).expect("deleted");
    // A changed kept entry still sets an effect, and names nothing anew in
    // its lists, which can no longer be checked.
    let mut emptied = before.clone();
    emptied.insert(gone_connector.into(), PolicyEntry::default());
    assert!(check(&emptied).expect_err("emptied").contains("sets no effect"));
    let mut renamed = before.clone();
    renamed.insert(
        gone_connector.into(),
        effects(serde_json::json!({
            "e": { "effect": "approval", "exclude": [gone_tool] }
        }))
        .remove("e")
        .expect("entry"),
    );
    assert!(check(&renamed).expect_err("a new name").contains(gone_tool));
    // A write that creates an entry for an uninstalled capability, or names
    // one anew in an installed set's entry, is refused.
    let mut created = before.clone();
    created.insert(gone_tool.into(), PolicyEntry::effect(Approval));
    assert!(check(&created).expect_err("created").contains(gone_tool));
    let mut named = before.clone();
    named.get_mut("ledger.read").expect("entry").admitted = Some(vec![
        gone_tool.into(),
        XERO_INVOICES.into(),
        "ledger.read.mercury_brex_treasury.brex_cash_accounts_list".into(),
    ]);
    assert!(check(&named).expect_err("a new name").contains("brex_cash_accounts_list"));
    // validate_policy, which knows no before, refuses every one of them.
    assert!(validate(&before).is_err());
}

// =============================================================================
// 5. The fill
// =============================================================================

#[test]
fn a_write_that_creates_a_set_entry_without_admitted_admits_the_sets_operations_less_excluded() {
    let registry = set_registry();
    let before = effects(serde_json::json!({ "pay": { "effect": "approval" } }));
    let mut after = effects(serde_json::json!({
        "pay": { "effect": "approval" },
        "ledger.read": { "effect": "unattended", "exclude": [QB] },
        XERO: { "effect": "approval" },
        XERO_INVOICES: { "effect": "approval" },
        "class:read": { "effect": "unattended" }
    }));
    let filled = fill_admitted_on_create(&registry, &before, &mut after, &BTreeSet::new());
    let expected_top = vec![
        XERO.to_string(),
        XERO_CONNECTIONS.to_string(),
        XERO_INVOICES.to_string(),
    ];
    let expected_xero = vec![
        XERO.to_string(),
        XERO_CONNECTIONS.to_string(),
        XERO_INVOICES.to_string(),
    ];
    assert_eq!(
        filled,
        BTreeMap::from([
            ("ledger.read".to_string(), expected_top.clone()),
            (XERO.to_string(), expected_xero.clone()),
        ])
    );
    assert_eq!(after["ledger.read"].admitted, Some(expected_top));
    assert_eq!(after[XERO].admitted, Some(expected_xero));
    // Only set keys are filled.
    assert_eq!(after[XERO_INVOICES].admitted, None);
    assert_eq!(after["class:read"].admitted, None);
    assert_eq!(after["pay"].admitted, None);
    // The fill is deterministic.
    let mut again = effects(serde_json::json!({
        "ledger.read": { "effect": "unattended", "exclude": [QB] },
        XERO: { "effect": "approval" }
    }));
    let refilled = fill_admitted_on_create(&registry, &before, &mut again, &BTreeSet::new());
    assert_eq!(refilled, filled);
}

#[test]
fn a_later_write_changes_admitted_only_when_it_names_it() {
    let registry = set_registry();
    // An entry that exists before the write is not filled, even with none.
    let before = effects(serde_json::json!({
        "ledger.read": { "effect": "unattended", "admitted": [XERO_INVOICES] }
    }));
    let mut after = effects(serde_json::json!({
        "ledger.read": { "effect": "denied", "admitted": [XERO_INVOICES] }
    }));
    assert!(fill_admitted_on_create(&registry, &before, &mut after, &BTreeSet::new()).is_empty());
    assert_eq!(
        after["ledger.read"].admitted,
        Some(vec![XERO_INVOICES.to_string()])
    );
    // A created entry whose `admitted` the write named keeps what it named;
    // `null` admits nothing, stored as an empty list.
    let mut after = effects(serde_json::json!({
        XERO: { "effect": "unattended", "admitted": [XERO_INVOICES] },
        "docs.suggest": { "effect": "unattended" }
    }));
    let named = BTreeSet::from([XERO.to_string(), "docs.suggest".to_string()]);
    assert!(
        fill_admitted_on_create(&registry, &PolicyEffects::new(), &mut after, &named).is_empty()
    );
    assert_eq!(after[XERO].admitted, Some(vec![XERO_INVOICES.to_string()]));
    assert_eq!(after["docs.suggest"].admitted, Some(Vec::new()));
}

#[test]
fn the_upgrade_fill_admits_every_set_entry_written_before_admitted_existed_once() {
    // `docs.suggest` stands for `cms.draft.create` of the spec's example: an
    // entry slice 2 accepted, keyed by what is now a set.
    let registry = set_registry();
    let mut stored = effects(serde_json::json!({
        "docs.suggest": { "effect": "unattended" },
        "ledger.read": { "effect": "unattended", "exclude": [QB] },
        XERO: { "effect": "approval", "admitted": [XERO_INVOICES] },
        "class:read": { "effect": "unattended" }
    }));
    // Before the fill the old entry admits nothing.
    assert_eq!(session(&stored, SUGGEST_REPLY).effect, Approval);
    let admitted = fill_admitted_upgrade(&registry, &mut stored, false);
    assert_eq!(
        admitted.expect("the fill ran"),
        BTreeMap::from([
            ("docs.suggest".to_string(), vec![SUGGEST_REPLY.to_string()]),
            (
                "ledger.read".to_string(),
                vec![
                    XERO.to_string(),
                    XERO_CONNECTIONS.to_string(),
                    XERO_INVOICES.to_string()
                ]
            ),
        ])
    );
    // The entry keeps deciding what it decided before.
    assert_eq!(session(&stored, SUGGEST_REPLY).effect, Unattended);
    // An entry that has `admitted` is not touched; with the marker set the
    // fill does nothing, and without it finds nothing left to fill.
    assert_eq!(stored[XERO].admitted, Some(vec![XERO_INVOICES.to_string()]));
    let filled = stored.clone();
    assert_eq!(fill_admitted_upgrade(&registry, &mut stored, true), None);
    assert_eq!(
        fill_admitted_upgrade(&registry, &mut stored, false),
        Some(BTreeMap::new())
    );
    assert_eq!(stored, filled);
    // A tool that joins the set after the fill is not admitted.
    let mut entries = set_entries();
    let late = "docs.suggest.google_workspace_docs.gdocs_suggestions_create";
    for entry in &mut entries {
        if entry.name == SUGGEST_GWD {
            entry.members.push(late.into());
        }
    }
    entries.push(node(
        late,
        CapabilityLevel::Tool,
        Some(SUGGEST_GWD),
        &[],
        CapabilityClass::Outward,
        RequestCategory::PublicationApprove,
        &["write_gated"],
        None,
        false,
    ));
    let grown = CapabilityRegistry::steps().with(entries).expect("registry");
    let resolve = |capability| {
        resolve_in(
            &grown,
            Preset::Standard,
            &stored,
            &[],
            capability,
            PolicyContext::Session,
        )
        .effect
    };
    assert_eq!(resolve(SUGGEST_REPLY), Unattended);
    assert_eq!(resolve(late), Approval);
    assert_eq!(
        not_admitted(&grown, "docs.suggest", &stored["docs.suggest"]),
        [late]
    );
}

#[test]
fn not_admitted_lists_the_sets_operations_neither_admitted_nor_excluded() {
    let registry = set_registry();
    let written = effects(serde_json::json!({
        "ledger.read": { "effect": "unattended", "exclude": [QB], "admitted": [XERO_INVOICES] }
    }));
    assert_eq!(
        not_admitted(&registry, "ledger.read", &written["ledger.read"]),
        [XERO, XERO_CONNECTIONS]
    );
    assert!(not_admitted(&registry, XERO_INVOICES, &written["ledger.read"]).is_empty());
    assert_eq!(
        registry.set_operations("ledger.read"),
        BTreeSet::from([
            QB_BILLS.to_string(),
            XERO.to_string(),
            XERO_CONNECTIONS.to_string(),
            XERO_INVOICES.to_string()
        ])
    );
    assert_eq!(
        registry.set_operations(QB),
        BTreeSet::from([QB_BILLS.to_string()])
    );
    assert!(registry.set_operations(QB_BILLS).is_empty());
    assert!(registry.set_operations("pay").is_empty());
}

// =============================================================================
// 6. The organization cap
// =============================================================================

#[test]
fn a_cap_keyed_by_a_set_caps_a_member_over_its_own_looser_workspace_entry() {
    let registry = set_registry();
    let written = effects(serde_json::json!({
        XERO_INVOICES: { "effect": "unattended" },
        "ledger.read": { "effect": "unattended", "exclude": [QB], "admitted": all_admitted() }
    }));
    let org = cap_entries(serde_json::json!({ "ledger.read": { "effect": "approval" } }));
    let caps = [CapRef {
        layer: "org",
        entries: &org,
    }];
    let capped = resolve_in(
        &registry,
        Preset::Standard,
        &written,
        &caps,
        XERO_INVOICES,
        PolicyContext::Session,
    );
    assert_eq!(capped.effect, Approval);
    assert_eq!(
        capped.source,
        EffectSource::Cap {
            layer: "org".into(),
            key: "ledger.read".into()
        }
    );
    // No exclusion of the workspace reaches the cap.
    let org = cap_entries(serde_json::json!({ "ledger.read": { "effect": "denied" } }));
    let caps = [CapRef {
        layer: "org",
        entries: &org,
    }];
    assert_eq!(
        resolve_in(
            &registry,
            Preset::Standard,
            &written,
            &caps,
            QB_BILLS,
            PolicyContext::Session
        )
        .effect,
        Denied
    );
    // A cap on a connector capability caps that connector's tools, and a
    // member's own looser cap entry does not lift its set's.
    let org = cap_entries(serde_json::json!({
        XERO: { "effect": "approval" },
        XERO_CONNECTIONS: { "effect": "unattended" }
    }));
    let caps = [CapRef {
        layer: "org",
        entries: &org,
    }];
    for member in [XERO_INVOICES, XERO_CONNECTIONS] {
        assert_eq!(
            resolve_in(
                &registry,
                Preset::Standard,
                &written,
                &caps,
                member,
                PolicyContext::Session
            )
            .effect,
            Approval,
            "{member}"
        );
    }
    assert_eq!(
        cap_effect(
            &org,
            registry.get(XERO_INVOICES).expect("registered"),
            Operation::in_tier(XERO_INVOICES, "read_only"),
            PolicyContext::Session
        ),
        Some((Approval, XERO.to_string()))
    );
    // A cap that names nothing of the member leaves it uncapped.
    assert_eq!(
        cap_effect(
            &org,
            registry.get(QB_BILLS).expect("registered"),
            Operation::in_tier(QB_BILLS, "write_gated"),
            PolicyContext::Session
        ),
        None
    );
}

#[test]
fn a_cap_keyed_by_a_set_bounds_the_limits_and_cancel_window_of_every_member() {
    let registry = set_registry();
    let org: PolicyCap = BTreeMap::from([(
        "payments.refund".to_string(),
        CapEntry {
            limits: Some(CapabilityLimits {
                max_per_step_minor: Some(5_000),
                period_cap: Some(PeriodCap {
                    max_minor: 50_000,
                    window_seconds: 86_400,
                }),
                currency: Some("USD".into()),
                ..CapabilityLimits::default()
            }),
            min_cancel_window_seconds: Some(900),
            ..CapEntry::default()
        },
    )]);
    let caps = [CapRef {
        layer: "org",
        entries: &org,
    }];
    let tool = registry.get(REFUND_TOOL).expect("registered");
    let op = Operation::in_tier(REFUND_TOOL, "write_gated");
    assert_eq!(cancel_window_seconds(tool, None, &caps, op), 900);
    let within = CapabilityLimits {
        max_per_step_minor: Some(1_000),
        period_cap: Some(PeriodCap {
            max_minor: 10_000,
            window_seconds: 86_400,
        }),
        currency: Some("USD".into()),
        ..CapabilityLimits::default()
    };
    limits_within_caps(tool, op, &within, &caps).expect("within the set's bounds");
    let above = CapabilityLimits {
        max_per_step_minor: Some(9_000),
        ..within
    };
    let why = limits_within_caps(tool, op, &above, &caps).expect_err("above the bound");
    assert!(why.contains("payments.refund"), "{why}");
    // A member of another set is not bounded by it.
    let other = registry.get(XERO_INVOICES).expect("registered");
    assert_eq!(
        cancel_window_seconds(
            other,
            None,
            &caps,
            Operation::in_tier(XERO_INVOICES, "read_only")
        ),
        0
    );
}

#[test]
fn a_cap_key_for_an_uninstalled_connector_capability_is_kept_and_matches_nothing() {
    let registry = set_registry();
    let gone = "ledger.read.mercury_brex_treasury";
    let gone_tool = "ledger.read.mercury_brex_treasury.mercury_accounts_list";
    assert!(registry.names_uninstalled_member(gone));
    assert!(registry.names_uninstalled_member(gone_tool));
    let org = cap_entries(serde_json::json!({
        gone: { "effect": "denied" },
        gone_tool: { "effect": "denied" },
        "ledger.read": { "effect": "approval" }
    }));
    validate_cap(&registry, &org).expect("a kept key validates");
    let written = effects(serde_json::json!({ "*": { "effect": "unattended" } }));
    let caps = [CapRef {
        layer: "org",
        entries: &org,
    }];
    // The installed members are capped by the family's entry only.
    for member in [XERO_INVOICES, QB_BILLS] {
        let resolution = resolve_in(
            &registry,
            Preset::Standard,
            &written,
            &caps,
            member,
            PolicyContext::Session,
        );
        assert_eq!(resolution.effect, Approval, "{member}");
        assert_eq!(
            resolution.source,
            EffectSource::Cap {
                layer: "org".into(),
                key: "ledger.read".into()
            }
        );
    }
}

#[test]
fn an_unknown_cap_key_still_fails_the_cap_closed() {
    let registry = set_registry();
    for key in [
        "ledger.nope",
        "nope.read.xero_accounting",
        "ledger.read.a.b.c",
        "ledger.read.Xero",
        "ledger.read.xero-accounting",
        "ledger.read..x",
        "pay.extra",
    ] {
        assert!(!registry.names_uninstalled_member(key), "{key}");
        let org = cap_entries(serde_json::json!({ key: { "effect": "approval" } }));
        assert!(validate_cap(&registry, &org).is_err(), "{key}");
    }
    // A workspace policy may not create an entry for an uninstalled name.
    let written = effects(serde_json::json!({
        "ledger.read.mercury_brex_treasury": { "effect": "approval" }
    }));
    assert!(validate(&written).is_err());
}

// =============================================================================
// 7. Effective effects
// =============================================================================

#[test]
fn the_effective_effects_cover_every_member_operation_per_tier() {
    let registry = set_registry();
    let written = effects(serde_json::json!({
        "ledger.read": { "effect": "unattended", "exclude": [QB], "admitted": all_admitted() }
    }));
    let rows = effective_effects(
        &registry,
        PolicyRef {
            preset: Preset::Standard,
            effects: &written,
        },
        &[],
    );
    let row = |capability: &str| {
        rows.iter()
            .find(|row| row.capability == capability)
            .unwrap_or_else(|| panic!("a row for {capability}"))
    };
    // A tool capability has a row per tier; a set has rows only for its
    // own operations: none for a top-level capability, the webhook
    // dispatch's alone for a connector capability.
    for entry in set_entries() {
        let found = rows.iter().filter(|row| row.capability == entry.name).count();
        let own = match entry.level {
            Some(CapabilityLevel::Tool) => entry.tiers.len(),
            _ if entry.name == XERO => 1,
            _ => 0,
        };
        assert_eq!(found, own, "{}", entry.name);
    }
    assert_eq!(row(XERO).tier.as_deref(), Some(WEBHOOK_DISPATCH_TIER));
    assert_eq!(row(XERO_INVOICES).tier.as_deref(), Some("read_only"));
    assert_eq!(row(XERO_INVOICES).session.effect, Unattended);
    assert_eq!(
        row(XERO_INVOICES).session.source,
        entry_source("ledger.read")
    );
    assert_eq!(row(QB_BILLS).tier.as_deref(), Some("write_gated"));
    assert_eq!(row(QB_BILLS).session.effect, Approval);
    // The webhook dispatch has its trigger-context row.
    assert_eq!(
        row(XERO).trigger.as_ref().map(|trigger| trigger.effect),
        Some(Unattended)
    );
}

// =============================================================================
// Review findings: step 3's tie, `admitted` after the fill, a set's own
// operations, the cap's fields
// =============================================================================

/// `limits` with a per-step cap and a daily period cap in USD.
fn usd_caps(per_step: u64, per_day: u64) -> serde_json::Value {
    serde_json::json!({
        "maxPerStepMinor": per_step,
        "periodCap": { "maxMinor": per_day, "windowSeconds": 86_400 },
        "currency": "USD"
    })
}

/// Step 3: an entry that does not admit the member does not decide alone.
/// When its effect ties with what the member has without it, the stricter
/// limits and cancel window govern the step and name the entry its uses
/// count on; when neither entry is as strict as the other, a person decides.
#[test]
fn a_tie_with_an_entry_that_does_not_admit_the_member_takes_the_stricter_entry() {
    let decide = |connector: serde_json::Value, top: serde_json::Value| {
        let written = effects(serde_json::json!({
            REFUND_STRIPE: connector,
            "payments.refund": top
        }));
        session(&written, REFUND_TOOL)
    };
    let unattended = |limits: serde_json::Value, admitted: serde_json::Value| serde_json::json!({ "effect": "unattended", "limits": limits, "admitted": admitted });
    // The connector entry, which does not admit the tool, would let it run
    // to 100 USD a step; the family entry, which does, to 10 USD.
    let looser_found = decide(
        unattended(usd_caps(10_000, 100_000), serde_json::json!([])),
        unattended(usd_caps(1_000, 10_000), serde_json::json!([REFUND_TOOL])),
    );
    assert_eq!(looser_found.effect, Unattended);
    assert_eq!(looser_found.entry_key.as_deref(), Some("payments.refund"));
    assert_eq!(looser_found.source, entry_source("payments.refund"));
    // The other way round, the entry found is the stricter, and governs.
    let stricter_found = decide(
        unattended(usd_caps(1_000, 10_000), serde_json::json!([])),
        unattended(usd_caps(10_000, 100_000), serde_json::json!([REFUND_TOOL])),
    );
    assert_eq!(stricter_found.effect, Unattended);
    assert_eq!(stricter_found.entry_key.as_deref(), Some(REFUND_STRIPE));
    // A lower per-step cap on one and a lower period cap on the other: no
    // one entry holds both bounds, so a person decides.
    let neither = decide(
        unattended(usd_caps(1_000, 500_000), serde_json::json!([])),
        unattended(usd_caps(10_000, 100_000), serde_json::json!([REFUND_TOOL])),
    );
    assert_eq!(neither.effect, Approval);
    assert_eq!(neither.entry_key, None);
    // Equal limits: the longer cancel window is the stricter; with equal
    // windows too, the entry that admits the member governs.
    let mut longer_wait = unattended(usd_caps(1_000, 10_000), serde_json::json!([]));
    longer_wait["cancelWindowSeconds"] = serde_json::json!(3_600);
    let waits = decide(
        longer_wait,
        unattended(usd_caps(1_000, 10_000), serde_json::json!([REFUND_TOOL])),
    );
    assert_eq!(waits.entry_key.as_deref(), Some(REFUND_STRIPE));
    let equal = decide(
        unattended(usd_caps(1_000, 10_000), serde_json::json!([])),
        unattended(usd_caps(1_000, 10_000), serde_json::json!([REFUND_TOOL])),
    );
    assert_eq!(equal.entry_key.as_deref(), Some("payments.refund"));
    // A shorthand with no limits bounds nothing, so the capped entry found
    // stays the stricter.
    let written = effects(serde_json::json!({
        REFUND_STRIPE: unattended(usd_caps(1_000, 10_000), serde_json::json!([])),
        "family:payments": { "effect": "unattended" }
    }));
    assert_eq!(
        session(&written, REFUND_TOOL).entry_key.as_deref(),
        Some(REFUND_STRIPE)
    );
    // Equal effects other than `unattended` name the entry that admits.
    let approval = decide(
        serde_json::json!({ "effect": "approval", "admitted": [] }),
        serde_json::json!({ "effect": "approval", "admitted": [REFUND_TOOL] }),
    );
    assert_eq!(approval.effect, Approval);
    assert_eq!(approval.entry_key.as_deref(), Some("payments.refund"));
    // A preset that ties names the entry found, as before.
    let read = effects(serde_json::json!({
        XERO: { "effect": "unattended", "admitted": [] }
    }));
    assert_eq!(
        session(&read, XERO_INVOICES).entry_key.as_deref(),
        Some(XERO)
    );
}

/// An administrator who removes `admitted` after the fill (a merge patch
/// deleting it, a body naming it `null`) admits nothing, and no later run of
/// the upgrade fill admits anything for that entry again.
#[test]
fn a_write_after_the_fill_that_names_admitted_null_admits_nothing_and_is_never_refilled() {
    let registry = set_registry();
    let mut stored = effects(serde_json::json!({ "docs.suggest": { "effect": "unattended" } }));
    fill_admitted_upgrade(&registry, &mut stored, false).expect("the fill ran");
    assert_eq!(session(&stored, SUGGEST_REPLY).effect, Unattended);
    // A merge patch deleting `admitted`.
    let patch = serde_json::json!({ "docs.suggest": { "admitted": null } });
    let mut merged = serde_json::to_value(&stored).expect("serialises");
    merge_patch(&mut merged, &patch);
    let mut after: PolicyEffects = serde_json::from_value(merged).expect("entries");
    assert_eq!(after["docs.suggest"].admitted, None);
    let named = admitted_named_by(&patch);
    assert_eq!(named, BTreeSet::from(["docs.suggest".to_string()]));
    assert!(fill_admitted_on_create(&registry, &stored, &mut after, &named).is_empty());
    assert_eq!(after["docs.suggest"].admitted, Some(Vec::new()));
    assert_eq!(session(&after, SUGGEST_REPLY).effect, Approval);
    // The upgrade, run again with or without its marker, admits nothing.
    let mut again = after.clone();
    assert_eq!(fill_admitted_upgrade(&registry, &mut again, true), None);
    assert_eq!(
        fill_admitted_upgrade(&registry, &mut again, false),
        Some(BTreeMap::new())
    );
    assert_eq!(again, after);
    assert_eq!(session(&again, SUGGEST_REPLY).effect, Approval);
    // A body naming it `null` does the same.
    let body = serde_json::json!({ "docs.suggest": { "effect": "unattended", "admitted": null } });
    let mut put = effects(body.clone());
    fill_admitted_on_create(&registry, &stored, &mut put, &admitted_named_by(&body));
    assert_eq!(put["docs.suggest"].admitted, Some(Vec::new()));
    // A body that leaves it out keeps what was stored (APR-AREQ11).
    let body = serde_json::json!({ "docs.suggest": { "effect": "approval" } });
    let mut put = effects(body.clone());
    assert!(admitted_named_by(&body).is_empty());
    fill_admitted_on_create(&registry, &stored, &mut put, &admitted_named_by(&body));
    assert_eq!(
        put["docs.suggest"].admitted,
        Some(vec![SUGGEST_REPLY.to_string()])
    );
    // A merge patch removing the entry, and a request with no entries,
    // name no `admitted`.
    assert!(admitted_named_by(&serde_json::json!({ "docs.suggest": null })).is_empty());
    assert!(admitted_named_by(&serde_json::Value::Null).is_empty());
}

#[test]
fn own_operations_are_none_for_a_top_level_capability_and_the_dispatch_for_a_connector() {
    let registry = set_registry();
    let own = |name: &str| {
        registry
            .get(name)
            .expect("registered")
            .own_operations()
            .into_iter()
            .map(|(op, contexts)| (op.tier.map(str::to_string), contexts))
            .collect::<Vec<_>>()
    };
    assert!(own("ledger.read").is_empty());
    assert!(own(QB).is_empty());
    assert!(own("payments.refund").is_empty());
    assert!(!registry.get(REFUND_STRIPE).expect("registered").has_own_operations());
    assert_eq!(
        own(XERO),
        [(Some("read_only".to_string()), vec![PolicyContext::Trigger])]
    );
    assert_eq!(
        own(XERO_INVOICES),
        [(Some("read_only".to_string()), vec![PolicyContext::Session])]
    );
    assert_eq!(own("pay"), [(None, vec![PolicyContext::Session])]);
}

/// The spend rule checks the operations calls carry, not a set's: a set's
/// entry with no caps that leaves no member unattended is accepted.
#[test]
fn a_spend_sets_entry_without_caps_that_leaves_no_member_unattended_is_accepted() {
    let registry = set_registry();
    let written = effects(serde_json::json!({
        "payments.refund": { "effect": "unattended", "admitted": [] },
        REFUND_TOOL: { "effect": "unattended", "limits": usd_caps(1_000, 10_000) }
    }));
    validate(&written).expect("no operation is unattended without caps");
    let rows = effective_effects(
        &registry,
        PolicyRef {
            preset: Preset::Standard,
            effects: &written,
        },
        &[],
    );
    assert!(
        rows.iter()
            .all(|row| row.capability != "payments.refund" && row.capability != REFUND_STRIPE)
    );
}

/// A member that joins a spend set later is admitted by no set's entry and
/// re-validates no policy, so a shorthand that would leave it unattended
/// without caps is refused even when every present member has its own capped
/// entry; with caps on the shorthand it is accepted.
#[test]
fn a_shorthand_that_would_leave_a_joining_spend_member_unattended_without_caps_is_refused() {
    let own = serde_json::json!({ "effect": "unattended", "limits": usd_caps(1_000, 10_000) });
    let written = effects(serde_json::json!({
        "family:payments": { "effect": "unattended" },
        REFUND_TOOL: own.clone()
    }));
    let why = validate(&written).expect_err("a joining connector");
    assert!(
        why.contains("joins the capability set 'payments.refund'")
            && why.contains("family:payments"),
        "{why}"
    );
    // A connector excluded from a stricter family entry: a tool it adds
    // later falls to the shorthand.
    let written = effects(serde_json::json!({
        "payments.refund": { "effect": "approval", "exclude": [REFUND_STRIPE] },
        "family:payments": { "effect": "unattended" },
        REFUND_TOOL: own.clone()
    }));
    let why = validate(&written).expect_err("a joining tool");
    assert!(
        why.contains(&format!("joins the capability set '{REFUND_STRIPE}'")),
        "{why}"
    );
    let written = effects(serde_json::json!({
        "family:payments": { "effect": "unattended", "limits": usd_caps(1_000, 10_000) },
        REFUND_TOOL: own
    }));
    validate(&written).expect("the shorthand carries both caps");
}

#[test]
fn the_organization_cap_refuses_exclude_and_admitted_naming_the_key_and_the_field() {
    let registry = set_registry();
    for field in ["exclude", "admitted"] {
        let cap = cap_entries(serde_json::json!({
            "ledger.read": { "effect": "approval", field: [QB] }
        }));
        let why = validate_cap(&registry, &cap).expect_err(field);
        assert!(why.contains("ledger.read") && why.contains(field), "{why}");
    }
    // Neither is ever written back.
    let cap = cap_entries(serde_json::json!({
        "ledger.read": { "effect": "approval", "exclude": [QB], "admitted": [QB_BILLS] }
    }));
    assert_eq!(
        serde_json::to_value(&cap["ledger.read"]).expect("serialises"),
        serde_json::json!({ "effect": "approval" })
    );
}
