// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The connector entries of the capability registry, and the tier attribute
//! of a connector operation.
//!
//! `specs/Department-SaaS-Connectors.md` § "Capabilities and Grant Bundles for
//! Connector Tool Calls" → "The connector entries of the registry" lists every
//! capability a connector tool or trigger operation may carry. APR-AREQ7 of
//! `specs/Interactive-Login-Requests.md` owns the registry itself (the step
//! capabilities, effects, keys and their resolution); this module holds only
//! the connector part of it, as a closed static table, so that
//! [`crate::schema::ConnectorPolicy`] can refuse a manifest naming a
//! capability that is not registered, or one whose class does not fit the
//! tier the manifest puts it in.
//!
//! The table is data reviewed with the spec: adding a capability is a spec
//! change, never a manifest change.

use std::collections::{BTreeMap, BTreeSet};

pub use ah_rest_api_contract::CapabilityClass;
use ah_rest_api_contract::org::RequestCategory;
use ah_rest_api_contract::{CapabilityRegistry, LimitField, RegistryEntry};
use serde::{Deserialize, Serialize};

use crate::schema::{ExtensionManifest, HTTP_WEBHOOK_SOURCE};

/// Whether an operation of `class` may run in the read tier
/// (`read_only_tools`): only `read` and `local` (§ "The tier attribute", the
/// invariant the presets rely on to nest).
///
/// The set equals [`CapabilityClass::is_inside`]'s, but the two rules are
/// different statements of the specs (where a call may run, against which
/// limits and cancel window apply), so each is spelled out on its own.
pub fn is_read_tier_class(class: CapabilityClass) -> bool {
    matches!(class, CapabilityClass::Read | CapabilityClass::Local)
}

/// The tier of a connector operation: where the call runs
/// (§ "The tier attribute"). A forbidden or unclassified tool has no tier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorTier {
    /// A `read_only_tools` entry, or a webhook dispatch: under `unattended` it
    /// runs in the session's own connector server.
    ReadOnly,
    /// A `write_gated_tools` rule: always held as a proposal and run by the
    /// approved-call executor, never by the session's server.
    WriteGated,
}

impl ConnectorTier {
    /// Both tiers, in the order of [`ah_rest_api_contract::KNOWN_TIERS`].
    pub const ALL: [ConnectorTier; 2] = [ConnectorTier::ReadOnly, ConnectorTier::WriteGated];

    /// The wire spelling (`read_only`, `write_gated`), the value of a
    /// `tier:<tier>` policy key. A test holds these to
    /// [`ah_rest_api_contract::KNOWN_TIERS`], which the generic layer checks
    /// a `tier:` key and a registry entry's tiers against.
    pub fn token(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::WriteGated => "write_gated",
        }
    }
}

/// One connector entry of the capability registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConnectorCapability {
    /// The registered name (`ledger.read`, `cms.publish.public`).
    pub name: &'static str,
    /// The class of the operations it covers.
    pub class: CapabilityClass,
    /// Its built-in grant bundle: one of the three approval categories of
    /// [`ah_rest_api_contract::APPROVAL_BUNDLES`].
    pub bundle: RequestCategory,
    /// The capability this one refines, if any. A refinement can only make a
    /// step stricter (APR-AREQ7, "Precedence").
    pub refines: Option<&'static str>,
    /// The limit fields of `CapabilityLimits` that can apply to it
    /// (§ "The connector entries of the registry", "Limit fields"): the
    /// amount fields exactly when every rule naming the capability has an
    /// `amount_field` (the manifest rule enforces this), and nothing else.
    pub limit_fields: &'static [LimitField],
    /// The tiers the section's tables give its operations: the read table's
    /// `Tier` column, and `write_gated` for every write ("Every write is
    /// `write_gated`"). [`connector_registry_entries`] uses these only for a
    /// capability that no given connector runs in any tier.
    pub section_tiers: &'static [ConnectorTier],
}

impl ConnectorCapability {
    /// The family: the first dot-separated segment of the name.
    pub fn family(&self) -> &'static str {
        self.name.split('.').next().unwrap_or(self.name)
    }

    /// Whether the amount limit fields (`maxPerStepMinor`, `periodCap`,
    /// `currency`) apply, so every rule naming it needs an `amount_field`.
    pub fn takes_amount_limits(&self) -> bool {
        self.limit_fields.contains(&LimitField::Amount)
    }

    /// The default cancel window in seconds: the class's (APR-AREQ9), `0` for
    /// `read` and `local` and `600` otherwise.
    pub fn default_cancel_window_seconds(&self) -> u64 {
        self.class.default_cancel_window_seconds()
    }

    /// This capability's entry of the shared registry, with the tiers its
    /// operations run in and whether it has a trigger operation.
    pub fn registry_entry(
        &self,
        tiers: &BTreeSet<ConnectorTier>,
        has_trigger_operation: bool,
    ) -> RegistryEntry {
        RegistryEntry {
            name: self.name.to_string(),
            family: self.family().to_string(),
            class: self.class,
            bundle: self.bundle,
            refines: self.refines.map(str::to_string),
            default_cancel_window_seconds: self.default_cancel_window_seconds(),
            limit_fields: self.limit_fields.to_vec(),
            tiers: tiers.iter().map(|tier| tier.token().to_string()).collect(),
            has_trigger_operation,
            level: None,
            member_of: None,
            members: Vec::new(),
        }
    }
}

const SPEND: RequestCategory = RequestCategory::SpendApprove;
const PUBLICATION: RequestCategory = RequestCategory::PublicationApprove;
const LEGAL: RequestCategory = RequestCategory::LegalApprove;

/// The amount fields, for a capability every rule of which has an
/// `amount_field`.
const AMOUNT: &[LimitField] = &[LimitField::Amount];
/// No limit field: every read and local capability (APR-AREQ9), and every
/// write without an amount (`counterparties`, `sites` and `templates` apply to
/// no connector capability).
const NO_LIMITS: &[LimitField] = &[];

const READ_ONLY: &[ConnectorTier] = &[ConnectorTier::ReadOnly];
const WRITE_GATED: &[ConnectorTier] = &[ConnectorTier::WriteGated];
const BOTH_TIERS: &[ConnectorTier] = &[ConnectorTier::ReadOnly, ConnectorTier::WriteGated];

/// A read or local capability: no limit field, and the tiers of its rows in
/// the read table.
const fn read(
    name: &'static str,
    class: CapabilityClass,
    bundle: RequestCategory,
    section_tiers: &'static [ConnectorTier],
) -> ConnectorCapability {
    ConnectorCapability {
        name,
        class,
        bundle,
        refines: None,
        limit_fields: NO_LIMITS,
        section_tiers,
    }
}

/// A write capability: always `write_gated`.
const fn write(
    name: &'static str,
    class: CapabilityClass,
    bundle: RequestCategory,
    refines: Option<&'static str>,
    limit_fields: &'static [LimitField],
) -> ConnectorCapability {
    ConnectorCapability {
        name,
        class,
        bundle,
        refines,
        limit_fields,
        section_tiers: WRITE_GATED,
    }
}

use CapabilityClass as C;

/// The connector entries of the registry: the section's two tables, 13 read
/// and local capabilities followed by 18 write capabilities, in the order the
/// spec lists them.
#[rustfmt::skip]
pub const CONNECTOR_CAPABILITIES: &[ConnectorCapability] = &[
    // Read and local capabilities.
    read("payments.read", C::Read, SPEND, READ_ONLY),
    read("ledger.read", C::Read, SPEND, BOTH_TIERS),
    read("treasury.read", C::Read, SPEND, READ_ONLY),
    read("crm.read", C::Read, PUBLICATION, READ_ONLY),
    read("email.read", C::Read, PUBLICATION, READ_ONLY),
    read("analytics.read", C::Read, PUBLICATION, READ_ONLY),
    read("cms.read", C::Read, PUBLICATION, BOTH_TIERS),
    read("social.read", C::Read, PUBLICATION, READ_ONLY),
    read("cms.preview", C::Local, PUBLICATION, READ_ONLY),
    read("docs.read", C::Read, LEGAL, READ_ONLY),
    read("knowledge.read", C::Read, PUBLICATION, READ_ONLY),
    read("contracts.read", C::Read, LEGAL, READ_ONLY),
    read("contracts.diff", C::Local, LEGAL, READ_ONLY),
    // Write capabilities.
    write("payments.refund", C::Spend, SPEND, None, AMOUNT),
    write("billing.credit_note.issue", C::Spend, SPEND, None, AMOUNT),
    write("billing.draft.create", C::Draft, SPEND, None, AMOUNT),
    write("billing.invoice.create", C::Spend, SPEND, None, NO_LIMITS),
    write("ledger.journal_entry.post", C::Spend, SPEND, None, AMOUNT),
    write("ledger.categorize", C::Spend, SPEND, None, NO_LIMITS),
    write("disputes.evidence.submit", C::Outward, SPEND, None, NO_LIMITS),
    write("cms.draft.create", C::Draft, PUBLICATION, None, NO_LIMITS),
    write("cms.publish.public", C::Outward, PUBLICATION, None, NO_LIMITS),
    write("social.post.public", C::Outward, PUBLICATION, None, NO_LIMITS),
    write("email.draft.create", C::Draft, PUBLICATION, None, NO_LIMITS),
    write("email.sequence.enroll", C::Outward, PUBLICATION, None, NO_LIMITS),
    write("crm.record.update", C::Record, PUBLICATION, None, NO_LIMITS),
    write("docs.suggest", C::Outward, PUBLICATION, None, NO_LIMITS),
    write("docs.suggest.legal", C::Outward, LEGAL, Some("docs.suggest"), NO_LIMITS),
    write("contracts.draft", C::Draft, LEGAL, None, NO_LIMITS),
    write("contracts.send", C::Binding, LEGAL, None, NO_LIMITS),
    write("knowledge.write", C::Record, PUBLICATION, None, NO_LIMITS),
];

/// The connector entries of the shared capability registry (APR-AREQ7), one
/// per capability of [`CONNECTOR_CAPABILITIES`], in its order, with the
/// attributes the given `connectors` give their operations
/// (§ "The connector entries of the registry", § "The tier attribute",
/// § "Triggers: the QuickBooks poll and the others"):
///
/// - **Every capability is registered**, whichever connectors are given. The
///   registry is closed and Agent Harbor's (APR-AREQ7: it "holds … the
///   connector capabilities of Department-SaaS-Connectors.md, which that
///   document lists"), so a policy key naming a connector capability means
///   the same whether or not a connector using it is installed.
/// - **`tiers`** are the tiers the capability's operations run in across the
///   connectors' `read_only_tools` (`read_only`) and `write_gated_tools`
///   (`write_gated`, for the rule's capability and every capability an
///   `escalate` condition of it can select, since the escalated call is the
///   same held call). A capability no given connector runs in any tier
///   (its connector is not installed, or its tools wait on decisions P and
///   O and are in no tier) takes the tiers the section's tables give it
///   ([`ConnectorCapability::section_tiers`]); the section does not say what
///   an entry of an unused capability carries, and its tables are the
///   reviewed statement of where each operation runs.
///   An `http-webhook` adapter's dispatch adds `read_only` to the tiers of
///   the capability it names.
/// - **`has_trigger_operation`** is true when some `[[trigger_adapters]]`
///   entry of the connectors names the capability. It has no fallback: the
///   section's trigger table lists adapters that all wait on GW8, and a
///   `trigger` effect means something only once an adapter exists.
/// - **class, bundle, refines, limit fields** and the default cancel window
///   come from the table.
///
/// A manifest naming a capability that is not registered (which validation
/// refuses) contributes nothing for that name. The function is pure: the
/// caller loads the manifests (the server from the same layered store as the
/// connector catalog).
pub fn connector_registry_entries<'m>(
    connectors: impl IntoIterator<Item = &'m ExtensionManifest>,
) -> Vec<RegistryEntry> {
    let mut tiers: BTreeMap<&str, BTreeSet<ConnectorTier>> = BTreeMap::new();
    let mut triggered: BTreeSet<&str> = BTreeSet::new();
    for manifest in connectors {
        if let Some(policy) = &manifest.connector_policy {
            for entry in &policy.read_only_tools {
                tiers
                    .entry(entry.capability.as_str())
                    .or_default()
                    .insert(ConnectorTier::ReadOnly);
            }
            for rule in &policy.write_gated_tools {
                let selectable = std::iter::once(rule.capability.as_str())
                    .chain(rule.escalate.iter().map(|condition| condition.capability.as_str()));
                for capability in selectable {
                    tiers.entry(capability).or_default().insert(ConnectorTier::WriteGated);
                }
            }
        }
        for adapter in &manifest.trigger_adapters {
            triggered.insert(adapter.capability.as_str());
            // A webhook dispatch is a `read_only` operation, because it sends
            // nothing to the provider (§ "The tier attribute"). A poll takes
            // the tier of the tool it names, which the tool's own entry
            // already gives.
            if adapter.source == HTTP_WEBHOOK_SOURCE {
                tiers
                    .entry(adapter.capability.as_str())
                    .or_default()
                    .insert(ConnectorTier::ReadOnly);
            }
        }
    }
    CONNECTOR_CAPABILITIES
        .iter()
        .map(|capability| {
            let used = tiers.get(capability.name).filter(|used| !used.is_empty());
            let tiers = match used {
                Some(used) => used.clone(),
                None => capability.section_tiers.iter().copied().collect(),
            };
            capability.registry_entry(&tiers, triggered.contains(capability.name))
        })
        .collect()
}

/// The capability registry of a server whose connectors are `connectors`: the
/// step capabilities of APR-AREQ4 with [`connector_registry_entries`] added.
/// An error means the connector table and the generic layer disagree (a name,
/// a bundle, a tier or a refinement the generic layer refuses), which is a
/// defect to fix, never a state to run in.
pub fn connector_capability_registry<'m>(
    connectors: impl IntoIterator<Item = &'m ExtensionManifest>,
) -> Result<CapabilityRegistry, String> {
    CapabilityRegistry::steps().with(connector_registry_entries(connectors))
}

/// The registry entries of a server whose connectors are `connectors`, with
/// the capability sets (§ "Capability sets: families, connectors and
/// tools"): every top-level connector capability as
/// [`connector_registry_entries`] gives it, with `level = top` and its
/// `members` (its connector capabilities) filled from the derivation, and
/// every derived connector and tool capability
/// ([`crate::capability_set::CapabilitySets::registry_entries`]), with its
/// level, its `member_of`, its members and its member-mapped `refines`.
pub fn capability_set_registry_entries<'m>(
    connectors: impl IntoIterator<Item = &'m ExtensionManifest>,
) -> Vec<RegistryEntry> {
    let connectors: Vec<&ExtensionManifest> = connectors.into_iter().collect();
    let sets = crate::capability_set::derive_capability_sets(connectors.iter().copied());
    let mut entries = connector_registry_entries(connectors.iter().copied());
    for entry in &mut entries {
        // Every top-level capability is a set, with members only while a
        // connector that names it is installed.
        entry.level = Some(ah_rest_api_contract::CapabilityLevel::Top);
        if let Some(record) = sets.get(&entry.name) {
            entry.members = record.members.iter().cloned().collect();
        }
    }
    entries.extend(sets.registry_entries());
    entries
}

/// The capability registry of a server whose connectors are `connectors`,
/// with the capability sets: the step capabilities of APR-AREQ4 with
/// [`capability_set_registry_entries`] added. As for
/// [`connector_capability_registry`], an error is a defect to fix.
pub fn capability_set_registry<'m>(
    connectors: impl IntoIterator<Item = &'m ExtensionManifest>,
) -> Result<CapabilityRegistry, String> {
    CapabilityRegistry::steps().with(capability_set_registry_entries(connectors))
}

/// The registered connector capability named `name`, compared whole.
pub fn connector_capability(name: &str) -> Option<&'static ConnectorCapability> {
    CONNECTOR_CAPABILITIES.iter().find(|entry| entry.name == name)
}

/// Whether `capability` refines `ancestor`, directly or through a chain of
/// `refines`. A capability does not refine itself. Unknown names refine
/// nothing. The walk is bounded by the table's length, so a cycle (which the
/// table's own test rules out) cannot loop.
pub fn refines(capability: &str, ancestor: &str) -> bool {
    let mut current = connector_capability(capability);
    for _ in 0..CONNECTOR_CAPABILITIES.len() {
        let Some(parent) = current.and_then(|entry| entry.refines) else {
            return false;
        };
        if parent == ancestor {
            return true;
        }
        current = connector_capability(parent);
    }
    false
}

/// The names of the capabilities whose bundle is `category`, for an error
/// that tells a manifest author which capability to name.
pub fn capabilities_in_bundle(category: &str) -> Vec<&'static str> {
    let Some(category) = RequestCategory::parse(category) else {
        return Vec::new();
    };
    CONNECTOR_CAPABILITIES
        .iter()
        .filter(|entry| entry.bundle == category)
        .map(|entry| entry.name)
        .collect()
}

/// The effective effect of a connector tool call in the `session` context,
/// given the effect the workspace's capability policy resolved for it
/// (`policy_effect`) and the session's trust class.
///
/// Under a third-party grant every connector tool is cross-service, and a
/// call to it is held for a first-party user's approval or refused: its
/// effective effect is `approval` or `denied`, and `unattended` is
/// unavailable to it whatever the preset says for trusted-local sessions
/// (the platform's Third-Party-Web-Integration.md § "Department SaaS
/// connector hosts through the out-of-uid broker", rule 10;
/// `specs/Department-SaaS-Connectors.md` § "The out-of-uid broker for
/// connector hosts (M8)", item 7). So `unattended` becomes `approval`, and
/// `approval` and `denied` are kept. A trusted-local session's effect is the
/// policy's, unchanged.
///
/// Deciding the effect is all this does: whether an `approval` call can be
/// held at all (a read-tier one cannot yet) is the caller's.
pub fn connector_call_effect(
    policy_effect: ah_rest_api_contract::Effect,
    trust_class: &ah_config_types::session_trust::SessionTrustClass,
) -> ah_rest_api_contract::Effect {
    use ah_rest_api_contract::Effect;
    match (trust_class.third_party_no_store(), policy_effect) {
        (Some(_), Effect::Unattended) => Effect::Approval,
        (_, effect) => effect,
    }
}

#[cfg(test)]
mod tests {
    //! The registry is a static table; these tests hold it to the naming
    //! rule and the two tables of the spec section, and hold the entries
    //! [`connector_registry_entries`] builds to the generic layer's
    //! `CapabilityRegistry`. No test double is used: the connectors given to
    //! the function are synthetic manifests parsed from TOML by the real
    //! parser, because the attributes under test (an `escalate` condition, a
    //! `[[trigger_adapters]]` entry) appear in no built-in manifest yet. The
    //! built-in manifests are tested in `builtin.rs`
    //! (`connector_capability_registry_tests`).

    use std::collections::HashSet;

    use super::*;
    use ah_rest_api_contract::{APPROVAL_BUNDLES, Capability, KNOWN_TIERS};

    /// The section's naming rule: two to four dot-separated segments of
    /// lowercase ASCII letters, digits and `_`, never equal to a request
    /// category, and no segment `approve`.
    #[test]
    fn every_connector_capability_follows_the_naming_rule() {
        let mut seen = HashSet::new();
        for entry in CONNECTOR_CAPABILITIES {
            let segments: Vec<&str> = entry.name.split('.').collect();
            assert!((2..=4).contains(&segments.len()), "{}", entry.name);
            for segment in &segments {
                assert!(
                    !segment.is_empty()
                        && segment
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
                    "{}",
                    entry.name
                );
                assert_ne!(*segment, "approve", "{}", entry.name);
            }
            assert!(
                !ah_org_context::is_request_category(entry.name),
                "{}",
                entry.name
            );
            assert!(
                seen.insert(entry.name),
                "{} is registered twice",
                entry.name
            );
            assert!(APPROVAL_BUNDLES.contains(&entry.bundle), "{}", entry.name);
            assert_eq!(entry.family(), segments[0]);
            if let Some(parent) = entry.refines {
                assert!(connector_capability(parent).is_some(), "{}", entry.name);
            }
            // A read or local capability takes no limit field (APR-AREQ9).
            if is_read_tier_class(entry.class) {
                assert!(entry.limit_fields.is_empty(), "{}", entry.name);
                assert!(!entry.section_tiers.is_empty(), "{}", entry.name);
            } else {
                // Every write is `write_gated`, and none may be in
                // `read_only_tools`.
                assert_eq!(
                    entry.section_tiers,
                    [ConnectorTier::WriteGated],
                    "{}",
                    entry.name
                );
            }
        }
    }

    /// The table is exactly the spec's: 31 entries, with these classes,
    /// bundles, refinements and limit fields.
    #[test]
    fn the_registry_matches_the_section_tables() {
        type Row = (
            &'static str,
            &'static str,
            &'static str,
            Option<&'static str>,
            bool,
        );
        let expected: [Row; 31] = [
            ("payments.read", "spend.approve", "read", None, false),
            ("ledger.read", "spend.approve", "read", None, false),
            ("treasury.read", "spend.approve", "read", None, false),
            ("crm.read", "publication.approve", "read", None, false),
            ("email.read", "publication.approve", "read", None, false),
            ("analytics.read", "publication.approve", "read", None, false),
            ("cms.read", "publication.approve", "read", None, false),
            ("social.read", "publication.approve", "read", None, false),
            ("cms.preview", "publication.approve", "local", None, false),
            ("docs.read", "legal.approve", "read", None, false),
            ("knowledge.read", "publication.approve", "read", None, false),
            ("contracts.read", "legal.approve", "read", None, false),
            ("contracts.diff", "legal.approve", "local", None, false),
            ("payments.refund", "spend.approve", "spend", None, true),
            (
                "billing.credit_note.issue",
                "spend.approve",
                "spend",
                None,
                true,
            ),
            ("billing.draft.create", "spend.approve", "draft", None, true),
            (
                "billing.invoice.create",
                "spend.approve",
                "spend",
                None,
                false,
            ),
            (
                "ledger.journal_entry.post",
                "spend.approve",
                "spend",
                None,
                true,
            ),
            ("ledger.categorize", "spend.approve", "spend", None, false),
            (
                "disputes.evidence.submit",
                "spend.approve",
                "outward",
                None,
                false,
            ),
            (
                "cms.draft.create",
                "publication.approve",
                "draft",
                None,
                false,
            ),
            (
                "cms.publish.public",
                "publication.approve",
                "outward",
                None,
                false,
            ),
            (
                "social.post.public",
                "publication.approve",
                "outward",
                None,
                false,
            ),
            (
                "email.draft.create",
                "publication.approve",
                "draft",
                None,
                false,
            ),
            (
                "email.sequence.enroll",
                "publication.approve",
                "outward",
                None,
                false,
            ),
            (
                "crm.record.update",
                "publication.approve",
                "record",
                None,
                false,
            ),
            (
                "docs.suggest",
                "publication.approve",
                "outward",
                None,
                false,
            ),
            (
                "docs.suggest.legal",
                "legal.approve",
                "outward",
                Some("docs.suggest"),
                false,
            ),
            ("contracts.draft", "legal.approve", "draft", None, false),
            ("contracts.send", "legal.approve", "binding", None, false),
            (
                "knowledge.write",
                "publication.approve",
                "record",
                None,
                false,
            ),
        ];
        let actual: Vec<Row> = CONNECTOR_CAPABILITIES
            .iter()
            .map(|e| {
                (
                    e.name,
                    e.bundle.as_str(),
                    e.class.as_str(),
                    e.refines,
                    e.takes_amount_limits(),
                )
            })
            .collect();
        assert_eq!(actual, expected);
        let read_tier =
            CONNECTOR_CAPABILITIES.iter().filter(|e| is_read_tier_class(e.class)).count();
        assert_eq!(read_tier, 13);
        assert_eq!(CONNECTOR_CAPABILITIES.len() - read_tier, 18);
    }

    #[test]
    fn lookup_family_and_cancel_window() {
        let ledger = connector_capability("ledger.read").expect("registered");
        assert_eq!(ledger.family(), "ledger");
        assert_eq!(ledger.default_cancel_window_seconds(), 0);
        let preview = connector_capability("cms.preview").expect("registered");
        assert_eq!(preview.class, CapabilityClass::Local);
        assert_eq!(preview.default_cancel_window_seconds(), 0);
        let post = connector_capability("ledger.journal_entry.post").expect("registered");
        assert_eq!(post.family(), "ledger");
        assert_eq!(post.default_cancel_window_seconds(), 600);
        assert_eq!(
            connector_capability("docs.suggest.legal").unwrap().family(),
            "docs"
        );
        for unknown in [
            "",
            "ledger",
            "ledger.read ",
            "Ledger.read",
            "spend.approve",
            "*",
        ] {
            assert!(connector_capability(unknown).is_none(), "{unknown:?}");
        }
    }

    #[test]
    fn refinement_is_directional_and_not_reflexive() {
        assert!(refines("docs.suggest.legal", "docs.suggest"));
        assert!(!refines("docs.suggest", "docs.suggest.legal"));
        assert!(!refines("docs.suggest", "docs.suggest"));
        assert!(!refines("docs.suggest.legal", "docs.read"));
        assert!(!refines("unknown.capability", "docs.suggest"));
        assert!(!refines("docs.suggest.legal", "unknown.capability"));
    }

    #[test]
    fn tier_and_class_wire_names_are_snake_case() {
        assert_eq!(
            serde_json::to_value(ConnectorTier::ReadOnly).unwrap(),
            serde_json::json!("read_only")
        );
        assert_eq!(
            serde_json::to_value(ConnectorTier::WriteGated).unwrap(),
            serde_json::json!("write_gated")
        );
        assert_eq!(
            serde_json::from_value::<ConnectorTier>(serde_json::json!("write_gated")).unwrap(),
            ConnectorTier::WriteGated
        );
        assert!(serde_json::from_value::<ConnectorTier>(serde_json::json!("write-gated")).is_err());
        for tier in [ConnectorTier::ReadOnly, ConnectorTier::WriteGated] {
            assert_eq!(
                serde_json::to_value(tier).unwrap(),
                serde_json::json!(tier.token())
            );
        }
        for entry in CONNECTOR_CAPABILITIES {
            assert_eq!(
                serde_json::to_value(entry.class).unwrap(),
                serde_json::json!(entry.class.as_str())
            );
        }
    }

    #[test]
    fn bundles_name_their_capabilities() {
        let legal = capabilities_in_bundle("legal.approve");
        assert_eq!(
            legal,
            [
                "docs.read",
                "contracts.read",
                "contracts.diff",
                "docs.suggest.legal",
                "contracts.draft",
                "contracts.send"
            ]
        );
        assert!(capabilities_in_bundle("task.create").is_empty());
    }

    /// `ConnectorTier`'s wire names are exactly the generic layer's
    /// `KNOWN_TIERS`, in order, so a `tier:` key the generic layer accepts
    /// names a connector tier and the other way round.
    #[test]
    fn connector_tier_wire_names_are_the_known_tiers() {
        let tokens: Vec<&str> = ConnectorTier::ALL.iter().map(|tier| tier.token()).collect();
        assert_eq!(tokens, KNOWN_TIERS);
        for tier in ConnectorTier::ALL {
            assert_eq!(
                serde_json::to_value(tier).unwrap(),
                serde_json::json!(tier.token())
            );
        }
    }

    fn manifest(text: &str) -> ExtensionManifest {
        toml::from_str(text).expect("the fixture manifest parses")
    }

    /// A synthetic connector: one read in the read tier, a write-gated rule
    /// with an `escalate` condition, a capability the registry does not hold,
    /// and a poll adapter.
    const FIXTURE: &str = r#"
name = "fixture-connector"
version = "1.0.0"
description = "A synthetic connector for the registry tests"
categories = ["saas-connector"]

[connector_policy]
department = "legal"
allowed_egress_hosts = ["api.fixture.test"]
read_only_tools = [
  { tool = "fixture.ledger.list", capability = "ledger.read" },
  { tool = "fixture.unknown.list", capability = "fixture.unknown" },
]
write_gated_tools = [
  { tool = "fixture.suggest", capability = "docs.suggest", artifact_dir = "departments/legal/outbox/suggestions", escalate = [
    { field = "$.folder_id", in_option = "legal_folder_ids", capability = "docs.suggest.legal" },
  ] },
]

[[trigger_adapters]]
id = "fixture-poll"
source = "schedule"
capability = "treasury.read"
"#;

    fn by_name(entries: &[RegistryEntry]) -> BTreeMap<&str, &RegistryEntry> {
        entries.iter().map(|entry| (entry.name.as_str(), entry)).collect()
    }

    /// With no connector given, every capability is still registered, with
    /// the section's tiers and no trigger operation, and the generic layer
    /// accepts the entries beside the step capabilities without a collision.
    #[test]
    fn every_capability_is_registered_with_the_section_tiers_when_no_connector_uses_it() {
        let entries = connector_registry_entries([]);
        assert_eq!(entries.len(), CONNECTOR_CAPABILITIES.len());
        for (entry, capability) in entries.iter().zip(CONNECTOR_CAPABILITIES) {
            assert_eq!(entry.name, capability.name);
            assert_eq!(entry.family, capability.family());
            assert_eq!(entry.class, capability.class);
            assert_eq!(entry.bundle, capability.bundle);
            assert_eq!(entry.refines.as_deref(), capability.refines);
            assert_eq!(entry.limit_fields, capability.limit_fields);
            assert_eq!(
                entry.default_cancel_window_seconds,
                if is_read_tier_class(capability.class) {
                    0
                } else {
                    600
                },
                "{}",
                entry.name
            );
            let section: Vec<&str> =
                capability.section_tiers.iter().map(|tier| tier.token()).collect();
            assert_eq!(entry.tiers, section, "{}", entry.name);
            assert!(!entry.has_trigger_operation, "{}", entry.name);
        }
        let registry = connector_capability_registry([]).expect("the generic layer accepts them");
        let steps = CapabilityRegistry::steps();
        assert_eq!(
            registry.entries().count(),
            steps.entries().count() + CONNECTOR_CAPABILITIES.len()
        );
        for step in Capability::ALL {
            assert!(
                connector_capability(step.name()).is_none(),
                "{}",
                step.name()
            );
            assert_eq!(registry.get(step.name()), steps.get(step.name()));
        }
        for entry in &entries {
            assert_eq!(registry.get(&entry.name), Some(entry));
        }
    }

    /// The tiers are the ones the given connectors run each capability in (an
    /// `escalate` capability runs in its rule's tier), the trigger flag
    /// follows `[[trigger_adapters]]`, and a capability the registry does not
    /// hold contributes nothing.
    #[test]
    fn tiers_and_trigger_operations_follow_the_given_connectors() {
        let fixture = manifest(FIXTURE);
        let entries = connector_registry_entries([&fixture]);
        let entries_by_name = by_name(&entries);
        assert_eq!(entries.len(), CONNECTOR_CAPABILITIES.len());
        assert!(!entries_by_name.contains_key("fixture.unknown"));
        // ledger.read spans both tiers in the section; this connector runs it
        // in the read tier only.
        assert_eq!(entries_by_name["ledger.read"].tiers, ["read_only"]);
        assert_eq!(entries_by_name["docs.suggest"].tiers, ["write_gated"]);
        assert_eq!(entries_by_name["docs.suggest.legal"].tiers, ["write_gated"]);
        // Not run by the fixture: the section's tiers.
        assert_eq!(
            entries_by_name["cms.read"].tiers,
            ["read_only", "write_gated"]
        );
        // The poll names treasury.read, which the fixture runs in no tier.
        assert!(entries_by_name["treasury.read"].has_trigger_operation);
        assert_eq!(entries_by_name["treasury.read"].tiers, ["read_only"]);
        let triggered: Vec<&str> = entries
            .iter()
            .filter(|entry| entry.has_trigger_operation)
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(triggered, ["treasury.read"]);

        // A second connector running ledger.read write-gated widens its tiers.
        let gated = manifest(&FIXTURE.replace(
            "{ tool = \"fixture.ledger.list\", capability = \"ledger.read\" },",
            "",
        ).replace(
            "write_gated_tools = [",
            "write_gated_tools = [\n  { tool = \"fixture.ledger.report\", capability = \"ledger.read\", artifact_dir = \"departments/finance/inbox/fixture/reads\", idempotent = true },",
        ));
        let entries = connector_registry_entries([&fixture, &gated]);
        assert_eq!(
            by_name(&entries)["ledger.read"].tiers,
            ["read_only", "write_gated"]
        );
        connector_capability_registry([&fixture, &gated]).expect("the generic layer accepts them");
    }

    /// A webhook dispatch is a `read_only` operation (§ "The tier
    /// attribute"), so an `http-webhook` adapter adds that tier to its
    /// capability even when the connector runs the capability's tools
    /// write-gated only; a poll adds no tier of its own.
    #[test]
    fn a_webhook_dispatch_runs_its_capability_in_the_read_tier() {
        let write_gated_only = FIXTURE
            .replace(
                "{ tool = \"fixture.ledger.list\", capability = \"ledger.read\" },",
                "",
            )
            .replace(
                "write_gated_tools = [",
                "write_gated_tools = [\n  { tool = \"fixture.ledger.report\", capability = \"ledger.read\", artifact_dir = \"departments/finance/inbox/fixture/reads\", idempotent = true },",
            );
        let polled = manifest(&write_gated_only);
        assert_eq!(
            by_name(&connector_registry_entries([&polled]))["ledger.read"].tiers,
            ["write_gated"]
        );
        let webhook = manifest(&format!(
            "{write_gated_only}\n[[trigger_adapters]]\nid = \"fixture-webhook\"\n\
             source = \"http-webhook\"\ncapability = \"ledger.read\"\n\
             signature_header = \"Fixture-Signature\"\n\
             signature_scheme = \"stripe-v1-hmac-sha256\"\nevents = [\"ledger.updated\"]\n"
        ));
        let entries = connector_registry_entries([&webhook]);
        let entries_by_name = by_name(&entries);
        assert_eq!(
            entries_by_name["ledger.read"].tiers,
            ["read_only", "write_gated"]
        );
        assert!(entries_by_name["ledger.read"].has_trigger_operation);
        // The poll on treasury.read is unchanged: the section's tier.
        assert_eq!(entries_by_name["treasury.read"].tiers, ["read_only"]);
        connector_capability_registry([&webhook]).expect("the generic layer accepts them");
    }

    /// Under a third-party grant `unattended` becomes `approval`, and
    /// `approval` and `denied` are kept; a trusted-local session keeps every
    /// effect (TPWI connector hosts rule 10; DSC M8 item 7).
    #[test]
    fn a_third_party_grant_makes_an_unattended_connector_effect_approval() {
        use ah_config_types::session_trust::{SessionTrustClass, ThirdPartyGrantPresence};
        use ah_rest_api_contract::Effect;
        let granted = SessionTrustClass::for_session(ThirdPartyGrantPresence::Present);
        let trusted = SessionTrustClass::for_session(ThirdPartyGrantPresence::Absent);
        for (effect, under_grant) in [
            (Effect::Unattended, Effect::Approval),
            (Effect::Approval, Effect::Approval),
            (Effect::Denied, Effect::Denied),
        ] {
            assert_eq!(
                connector_call_effect(effect, &granted),
                under_grant,
                "{effect:?}"
            );
            assert_eq!(
                connector_call_effect(effect, &trusted),
                effect,
                "{effect:?}"
            );
        }
    }
}
