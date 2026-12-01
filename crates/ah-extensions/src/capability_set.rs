// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Capability sets: the connector and tool capabilities derived beneath every
//! top-level connector capability.
//!
//! `specs/Department-SaaS-Connectors.md` § "Capabilities and Grant Bundles for
//! Connector Tool Calls" → "Capability sets: families, connectors and tools"
//! gives every connector capability three levels:
//!
//! | Level                | Spelled                                   | Example                                                             |
//! | -------------------- | ----------------------------------------- | ------------------------------------------------------------------- |
//! | top-level capability | a name of [`CONNECTOR_CAPABILITIES`]      | `cms.publish.public`                                                |
//! | connector capability | `<top-level>.<connector segment>`         | `cms.publish.public.cms_social_publisher`                           |
//! | tool capability      | `<connector capability>.<tool segment>`   | `cms.publish.public.cms_social_publisher.wordpress_posts_publish`   |
//!
//! A top-level capability is the set of its connector capabilities, and a
//! connector capability the set of its tool capabilities. A manifest names
//! only the top level; the other two are derived here, from the connectors
//! the server's Extension store serves, and never written in a manifest.
//!
//! Everything in this module is pure: the caller loads the manifests (the same
//! input as [`connector_registry_entries`]). Nothing here is wired into the
//! server's registry or its resolution yet; that is a later slice.
//!
//! [`connector_registry_entries`]: crate::connector_capability::connector_registry_entries

use std::collections::{BTreeMap, BTreeSet};

use ah_rest_api_contract::org::RequestCategory;
use ah_rest_api_contract::{Capability, CapabilityClass, LimitField, RegistryEntry};

use crate::connector_capability::{
    CONNECTOR_CAPABILITIES, ConnectorCapability, ConnectorTier, connector_capability,
};
use crate::schema::{ExtensionManifest, HTTP_WEBHOOK_SOURCE};

/// The connector segment of the Extension `extension`: its name with each `-`
/// replaced by `_` (`cms-social-publisher` → `cms_social_publisher`).
pub fn connector_segment(extension: &str) -> String {
    extension.replace('-', "_")
}

/// The tool segment of the tool `tool`: its name with each `.` replaced by
/// `_` (`wordpress.posts.publish` → `wordpress_posts_publish`).
pub fn tool_segment(tool: &str) -> String {
    tool.replace('.', "_")
}

/// The connector capability of `extension` under the top-level capability
/// `top`: `<top>.<connector segment>` (`ledger.read.xero_accounting`).
pub fn connector_set_capability(top: &str, extension: &str) -> String {
    format!("{top}.{}", connector_segment(extension))
}

/// The capability of one call of `tool` of the connector `extension` under
/// the top-level capability `top`, its tool capability:
/// `<top>.<connector segment>.<tool segment>`
/// (`cms.publish.public.cms_social_publisher.wordpress_posts_publish`).
pub fn operation_capability(extension: &str, top: &str, tool: &str) -> String {
    format!(
        "{}.{}",
        connector_set_capability(top, extension),
        tool_segment(tool)
    )
}

/// The level of a capability (§ "Capability sets", "The three levels").
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CapabilityLevel {
    /// A family capability or a write's named capability: a name of
    /// [`CONNECTOR_CAPABILITIES`].
    Top,
    /// `<top-level capability>.<connector segment>`.
    Connector,
    /// `<connector capability>.<tool segment>`.
    Tool,
}

/// One capability of a set, at any of the three levels, as the installed
/// connectors give it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityRecord {
    /// Its name.
    pub name: String,
    /// Its level.
    pub level: CapabilityLevel,
    /// The top-level capability it is, or is beneath. A member takes its
    /// class, bundle, default cancel window and limit fields from it.
    pub top_level: &'static ConnectorCapability,
    /// The set it is a direct member of: the top-level capability for a
    /// connector capability, the connector capability for a tool capability,
    /// and nothing for a top-level capability.
    pub member_of: Option<String>,
    /// The connector (the Extension's name), for a connector or tool
    /// capability.
    pub extension: Option<String>,
    /// The tool, for a tool capability.
    pub tool: Option<String>,
    /// The tiers its operations run in. A tool capability's is its tool's
    /// (`read_only` for a `read_only_tools` entry, `write_gated` for a rule,
    /// its `escalate` capabilities included); a set's is the union of its
    /// members', with `read_only` added for a webhook dispatch.
    pub tiers: BTreeSet<ConnectorTier>,
    /// For a connector capability: whether one of its connector's
    /// `http-webhook` adapters names its top-level capability, so the
    /// dispatch is one of its operations.
    pub has_webhook_dispatch: bool,
    /// Its direct members, by name (empty for a tool capability, and for a
    /// connector capability whose one operation is a webhook dispatch).
    pub members: BTreeSet<String>,
    /// The capability it refines. A top-level capability keeps the
    /// registry's `refines`. A member of a top-level capability that refines
    /// P refines P's member with the same connector segment (connector
    /// level), or with the same connector and tool segments (tool level),
    /// when that member exists; otherwise it refines nothing
    /// (§ "How this composes with the generic layer", `refines`).
    pub refines: Option<String>,
}

impl CapabilityRecord {
    /// The family: the first segment, the same at every level.
    pub fn family(&self) -> &str {
        self.top_level.family()
    }

    /// The class, its top-level capability's.
    pub fn class(&self) -> CapabilityClass {
        self.top_level.class
    }

    /// The bundle, its top-level capability's.
    pub fn bundle(&self) -> RequestCategory {
        self.top_level.bundle
    }

    /// The default cancel window in seconds, its top-level capability's.
    pub fn default_cancel_window_seconds(&self) -> u64 {
        self.top_level.default_cancel_window_seconds()
    }

    /// The limit fields that can apply, its top-level capability's.
    pub fn limit_fields(&self) -> &'static [LimitField] {
        self.top_level.limit_fields
    }

    /// Its entry of the shared registry (APR-AREQ7): the family is its first
    /// segment, `refines` the member-mapped refinement, and it has a trigger
    /// operation when it is a connector capability with a webhook dispatch.
    ///
    /// A poll's operation is the tool capability of the tool it names, but a
    /// `[[trigger_adapters]]` entry does not name a tool yet, so no tool
    /// capability has a trigger operation today.
    ///
    /// It is the top-level capability's entry
    /// ([`ConnectorCapability::registry_entry`]) with this record's own name,
    /// tiers and refinement, so the fields a member takes from its set are
    /// filled in one place.
    pub fn registry_entry(&self) -> RegistryEntry {
        let mut entry = self.top_level.registry_entry(&self.tiers, self.has_webhook_dispatch);
        entry.name = self.name.clone();
        entry.refines = self.refines.clone();
        entry
    }
}

/// The capability sets the given connectors make: a record for every
/// top-level capability that has a member, and for every connector and tool
/// capability beneath one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CapabilitySets {
    records: BTreeMap<String, CapabilityRecord>,
}

impl CapabilitySets {
    /// The record named `name`, compared whole.
    pub fn get(&self, name: &str) -> Option<&CapabilityRecord> {
        self.records.get(name)
    }

    /// Every record, by name.
    pub fn records(&self) -> impl Iterator<Item = &CapabilityRecord> {
        self.records.values()
    }

    /// The derived records (connector and tool capabilities), by name.
    pub fn derived(&self) -> impl Iterator<Item = &CapabilityRecord> {
        self.records.values().filter(|record| record.level != CapabilityLevel::Top)
    }

    /// The direct members of the set `name`, by name (none for a name that
    /// is not a set the connectors make).
    pub fn members<'s>(&'s self, name: &str) -> impl Iterator<Item = &'s CapabilityRecord> {
        self.records
            .get(name)
            .into_iter()
            .flat_map(|record| record.members.iter())
            .filter_map(|member| self.records.get(member))
    }

    /// The registry entries of the derived records: the connector and tool
    /// capabilities ([`CapabilityRecord::registry_entry`]). Top-level names
    /// are registered already, by the connector table.
    pub fn registry_entries(&self) -> Vec<RegistryEntry> {
        self.derived().map(CapabilityRecord::registry_entry).collect()
    }
}

impl CapabilitySets {
    /// The record of the top-level capability `top`, created on first use.
    fn top_record(&mut self, top: &'static ConnectorCapability) -> &mut CapabilityRecord {
        self.records.entry(top.name.to_string()).or_insert_with(|| CapabilityRecord {
            name: top.name.to_string(),
            level: CapabilityLevel::Top,
            top_level: top,
            member_of: None,
            extension: None,
            tool: None,
            tiers: BTreeSet::new(),
            has_webhook_dispatch: false,
            members: BTreeSet::new(),
            refines: top.refines.map(str::to_string),
        })
    }

    /// The record of `extension`'s connector capability under `top`, created
    /// (and made a member of `top`) on first use. Returns its name.
    fn connector_record(&mut self, top: &'static ConnectorCapability, extension: &str) -> String {
        let name = connector_set_capability(top.name, extension);
        self.top_record(top).members.insert(name.clone());
        self.records.entry(name.clone()).or_insert_with(|| CapabilityRecord {
            name: name.clone(),
            level: CapabilityLevel::Connector,
            top_level: top,
            member_of: Some(top.name.to_string()),
            extension: Some(extension.to_string()),
            tool: None,
            tiers: BTreeSet::new(),
            has_webhook_dispatch: false,
            members: BTreeSet::new(),
            refines: None,
        });
        name
    }

    /// Add one tool operation of `extension` under the top-level capability
    /// named `capability`, in `tier`: its tool capability, its connector
    /// capability and the top-level record all run in that tier. A name the
    /// registry does not hold contributes nothing (validation refuses it).
    fn add_tool(&mut self, extension: &str, capability: &str, tool: &str, tier: ConnectorTier) {
        let Some(top) = connector_capability(capability) else {
            return;
        };
        let connector = self.connector_record(top, extension);
        let name = operation_capability(extension, top.name, tool);
        let record = self.records.entry(name.clone()).or_insert_with(|| CapabilityRecord {
            name: name.clone(),
            level: CapabilityLevel::Tool,
            top_level: top,
            member_of: Some(connector.clone()),
            extension: Some(extension.to_string()),
            tool: Some(tool.to_string()),
            tiers: BTreeSet::new(),
            has_webhook_dispatch: false,
            members: BTreeSet::new(),
            refines: None,
        });
        record.tiers.insert(tier);
        if let Some(set) = self.records.get_mut(&connector) {
            set.members.insert(name);
            set.tiers.insert(tier);
        }
        self.top_record(top).tiers.insert(tier);
    }

    /// Add a webhook dispatch of `extension` admitting data of the family
    /// capability named `capability`: its operation is the connector
    /// capability, in the read tier (§ "The tier attribute": the dispatch
    /// sends nothing to the provider).
    fn add_webhook_dispatch(&mut self, extension: &str, capability: &str) {
        let Some(top) = connector_capability(capability) else {
            return;
        };
        let connector = self.connector_record(top, extension);
        if let Some(set) = self.records.get_mut(&connector) {
            set.has_webhook_dispatch = true;
            set.tiers.insert(ConnectorTier::ReadOnly);
        }
        self.top_record(top).tiers.insert(ConnectorTier::ReadOnly);
    }

    /// The capability `record` refines, by the member rule: a top-level
    /// capability keeps the registry's; a member of a top-level capability
    /// that refines P refines P's member with the same connector (and tool)
    /// segments, when the connectors make it.
    fn member_refinement(&self, record: &CapabilityRecord) -> Option<String> {
        let parent = record.top_level.refines?;
        let parent_member = match record.level {
            CapabilityLevel::Top => return Some(parent.to_string()),
            CapabilityLevel::Connector => {
                connector_set_capability(parent, record.extension.as_deref()?)
            }
            CapabilityLevel::Tool => operation_capability(
                record.extension.as_deref()?,
                parent,
                record.tool.as_deref()?,
            ),
        };
        self.records.contains_key(&parent_member).then_some(parent_member)
    }
}

/// Derive the capability sets of `connectors` (§ "Capability sets",
/// "How the sets are derived" and the membership rule):
///
/// - a connector capability exists for each pair of a connector and a
///   top-level capability that one of the connector's `read_only_tools`
///   entries, `write_gated_tools` rules (the rule's `capability` and each of
///   its `escalate` capabilities) or `http-webhook` adapters names;
/// - a tool capability exists for each such entry or rule capability and its
///   tool. Its tier is its tool's: `read_only` for a `read_only_tools` entry,
///   `write_gated` for a rule, its `escalate` capabilities included, since the
///   escalated call is the same held call;
/// - a set's tiers are the union of its members', plus `read_only` for a
///   webhook dispatch; a connector capability with a webhook and no tool has
///   no members;
/// - `refines` follows the member rule ([`CapabilityRecord::refines`]).
///
/// A capability the registry does not hold contributes nothing, as in
/// [`crate::connector_capability::connector_registry_entries`]. A poll adds no
/// capability: it takes the tool capability of the tool it names, which the
/// tool's own entry derives. Over manifests that pass validation every
/// derived name is distinct ([`validate_derived_names`]); over others, two
/// operations that derive one name share its record.
pub fn derive_capability_sets<'m>(
    connectors: impl IntoIterator<Item = &'m ExtensionManifest>,
) -> CapabilitySets {
    let mut sets = CapabilitySets::default();
    for manifest in connectors {
        let extension = manifest.name.as_str();
        if let Some(policy) = &manifest.connector_policy {
            for entry in &policy.read_only_tools {
                sets.add_tool(
                    extension,
                    &entry.capability,
                    &entry.tool,
                    ConnectorTier::ReadOnly,
                );
            }
            for rule in &policy.write_gated_tools {
                let selectable = std::iter::once(rule.capability.as_str())
                    .chain(rule.escalate.iter().map(|condition| condition.capability.as_str()));
                for capability in selectable {
                    sets.add_tool(extension, capability, &rule.tool, ConnectorTier::WriteGated);
                }
            }
        }
        for adapter in &manifest.trigger_adapters {
            if adapter.source == HTTP_WEBHOOK_SOURCE {
                sets.add_webhook_dispatch(extension, &adapter.capability);
            }
        }
    }
    let refinements: Vec<(String, Option<String>)> = sets
        .records
        .values()
        .map(|record| (record.name.clone(), sets.member_refinement(record)))
        .collect();
    for (name, refines) in refinements {
        if let Some(record) = sets.records.get_mut(&name) {
            record.refines = refines;
        }
    }
    sets
}

/// The "derived names" rule of § "The manifest rule", for the connector
/// `manifest` (one with a `[connector_policy]`). It refuses, with a message
/// naming the connector and the offending name:
///
/// 1. a connector name that is not lowercase ASCII letters, digits and `-`;
/// 2. two tools (read or write) with the same tool segment;
/// 3. a derived connector or tool capability that breaks the registry's
///    naming rule (lowercase ASCII letters, digits and `_` per segment, no
///    segment `approve`, never a request category, at most two segments more
///    than its top-level capability), or equals a registered name.
///
/// Checking each connector against the registered names alone keeps the
/// names of *different* connectors apart too, so the server never compares
/// two manifests. Say two connectors derive one name `N`, from the top-level
/// capabilities `T1` and `T2`. Both are prefixes of `N`. If `T1 = T2`, the
/// next segment of `N` is both connector segments, so (by rule 1) the two
/// connectors have the same name, which one store serves once. Otherwise one
/// is a proper prefix of the other, say `T2 = T1.x…`. `N` has at most two
/// segments more than `T1` and at least one more than `T2`, so `T2` has one
/// segment more than `T1`, `T1.c1`: a name the first connector derives, which
/// rule 3 refuses as equal to a registered name.
pub(crate) fn validate_derived_names(manifest: &ExtensionManifest) -> Result<(), String> {
    let connector = manifest.name.as_str();
    if connector.is_empty()
        || !connector
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(format!(
            "connector name '{connector}' is not lowercase ASCII letters, digits and '-': its \
             connector segment names its capabilities (each '-' becomes '_')"
        ));
    }
    if let Some(policy) = &manifest.connector_policy {
        let tools = policy
            .read_only_tools
            .iter()
            .map(|entry| entry.tool.as_str())
            .chain(policy.write_gated_tools.iter().map(|rule| rule.tool.as_str()));
        let mut segments: BTreeMap<String, &str> = BTreeMap::new();
        for tool in tools {
            let segment = tool_segment(tool);
            if let Some(other) = segments.insert(segment.clone(), tool) {
                if other != tool {
                    return Err(format!(
                        "connector '{connector}': tools '{other}' and '{tool}' have the same \
                         tool segment '{segment}', so they would share a tool capability"
                    ));
                }
            }
        }
    }
    let sets = derive_capability_sets([manifest]);
    for record in sets.derived() {
        let name = record.name.as_str();
        if let Some(reason) = naming_rule_violation(name, record.top_level.name) {
            // A tool name may hold '-' and uppercase letters as far as the
            // tool lists go, but its tool segment keeps them, so say which
            // tool and what a connector with capabilities needs of it.
            let tool = record
                .tool
                .as_deref()
                .map(|tool| {
                    format!(
                        "; tool '{tool}' of a connector with a [connector_policy] must be \
                         lowercase ASCII letters, digits, '_' and '.', because its tool segment \
                         (each '.' becomes '_') names a capability"
                    )
                })
                .unwrap_or_default();
            return Err(format!(
                "connector '{connector}': derived capability '{name}' breaks the registry's \
                 naming rule: {reason}{tool}"
            ));
        }
        if is_registered_name(name) {
            return Err(format!(
                "connector '{connector}': derived capability '{name}' equals the registered \
                 capability '{name}'; rename the connector or the tool"
            ));
        }
    }
    Ok(())
}

/// Why the derived name `name` beneath the top-level capability `top` breaks
/// the registry's naming rule (§ "Capability sets": every part of the
/// 2026-11-16 rule but the length, and at most two segments more than its
/// top-level capability), or `None` when it keeps it.
fn naming_rule_violation(name: &str, top: &str) -> Option<String> {
    let segments: Vec<&str> = name.split('.').collect();
    if let Some(segment) = segments.iter().find(|segment| {
        segment.is_empty()
            || !segment
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    }) {
        return Some(format!(
            "segment '{segment}' is not lowercase ASCII letters, digits and '_'"
        ));
    }
    if segments.contains(&"approve") {
        return Some("a segment is 'approve'".to_string());
    }
    if ah_org_context::is_request_category(name) {
        return Some("it is a request category".to_string());
    }
    // Always true of a name built by `connector_set_capability` or
    // `operation_capability` from validated parts, since neither segment has
    // a dot; checked so the rule stays whole if the spelling ever changes.
    let limit = top.split('.').count() + 2;
    if segments.len() > limit {
        return Some(format!(
            "it has {} segments, more than the {limit} its top-level capability '{top}' allows",
            segments.len()
        ));
    }
    None
}

/// Whether `name` is registered whichever connectors are installed: a step
/// capability of APR-AREQ4 or a top-level connector capability of
/// [`CONNECTOR_CAPABILITIES`].
fn is_registered_name(name: &str) -> bool {
    CONNECTOR_CAPABILITIES.iter().any(|capability| capability.name == name)
        || Capability::ALL.iter().any(|step| step.name() == name)
}

#[cfg(test)]
mod tests {
    //! Tests of the capability-set derivation and its names
    //! (`specs/Department-SaaS-Connectors.md` § "Capability sets: families,
    //! connectors and tools", § "The connector entries of the registry").
    //!
    //! No test double is used. The built-in manifests are read through the
    //! real embedded catalog. The attributes no built-in manifest has yet (an
    //! `escalate` condition, an `http-webhook` adapter, a rule naming
    //! `docs.suggest.legal` itself) come from synthetic manifests parsed and
    //! validated by the real manifest parser, which is the same input the
    //! server's store would hand the derivation.

    use super::*;
    use crate::builtin::BuiltinCatalog;
    use crate::connector_capability::connector_registry_entries;
    use crate::schema::SAAS_CONNECTOR_CATEGORY;
    use ah_lib_loader::AhLib;
    use ah_rest_api_contract::CapabilityRegistry;

    fn catalog() -> (BuiltinCatalog, tempfile::TempDir) {
        let cache = tempfile::tempdir().expect("a temporary cache directory");
        let catalog = BuiltinCatalog::discover(&AhLib::embedded())
            .with_cache_root(cache.path().to_path_buf());
        (catalog, cache)
    }

    fn builtin_connectors(catalog: &BuiltinCatalog) -> Vec<&ExtensionManifest> {
        catalog
            .entries()
            .filter(|entry| entry.manifest.has_category(SAAS_CONNECTOR_CATEGORY))
            .map(|entry| &entry.manifest)
            .collect()
    }

    /// The write members the rules of `connectors` call for, spelled out
    /// from each rule directly rather than through the derivation: for every
    /// `write_gated_tools` rule, its capability and each `escalate`
    /// capability whose class is not a read-tier class, the connector
    /// capability `<capability>.<connector>` and the tool capability
    /// `<capability>.<connector>.<tool>` (`-` and `.` written as `_`).
    fn expected_write_members(
        connectors: &[&ExtensionManifest],
    ) -> (BTreeSet<String>, BTreeSet<String>) {
        let mut connector_level = BTreeSet::new();
        let mut tool_level = BTreeSet::new();
        for manifest in connectors {
            let Some(policy) = &manifest.connector_policy else {
                continue;
            };
            let connector = manifest.name.replace('-', "_");
            for rule in &policy.write_gated_tools {
                let tool = rule.tool.replace('.', "_");
                let capabilities = std::iter::once(rule.capability.as_str())
                    .chain(rule.escalate.iter().map(|condition| condition.capability.as_str()));
                for capability in capabilities {
                    let class = crate::connector_capability::connector_capability(capability)
                        .expect("a built-in rule names a registered capability")
                        .class;
                    if crate::connector_capability::is_read_tier_class(class) {
                        continue;
                    }
                    connector_level.insert(format!("{capability}.{connector}"));
                    tool_level.insert(format!("{capability}.{connector}.{tool}"));
                }
            }
        }
        (connector_level, tool_level)
    }

    fn manifest(text: &str) -> ExtensionManifest {
        let manifest: ExtensionManifest =
            toml::from_str(text).expect("the fixture manifest parses");
        manifest.validate().expect("the fixture manifest validates");
        manifest
    }

    /// A synthetic Google Docs connector, named as the built-in one so that
    /// its names are the spec's examples: a read, a reply rule escalating to
    /// `docs.suggest.legal`, a rule naming `docs.suggest.legal` alone, and a
    /// webhook adapter on a family none of its tools names.
    const DOCS: &str = r#"
name = "google-workspace-docs"
version = "1.0.0"
description = "A synthetic Google Docs connector for the capability-set tests"
categories = ["saas-connector"]

[[options]]
key = "legal_folder_ids"
type = "json"
schema = { type = "array", items = { type = "string" } }

[connector_policy]
department = "legal"
allowed_egress_hosts = ["docs.googleapis.com"]
read_only_tools = [
  { tool = "gdocs.comments.list", capability = "docs.read" },
]
write_gated_tools = [
  { tool = "gdocs.comments.reply", capability = "docs.suggest", artifact_dir = "departments/legal/outbox/suggestions", escalate = [
    { field = "$.folder_ids", in_option = "legal_folder_ids", capability = "docs.suggest.legal" },
  ] },
  { tool = "gdocs.legal_notes.create", capability = "docs.suggest.legal", artifact_dir = "departments/legal/outbox/suggestions" },
]

[[trigger_adapters]]
id = "contracts-webhook"
source = "http-webhook"
capability = "contracts.read"
signature_header = "Fixture-Signature"
signature_scheme = "stripe-v1-hmac-sha256"
events = ["envelope.completed"]
"#;

    /// A synthetic connector whose only rule names `docs.suggest.legal`, so
    /// its members have no `docs.suggest` counterpart to refine.
    const LEGAL_ONLY: &str = r#"
name = "legal-notes"
version = "1.0.0"
description = "A synthetic connector with a docs.suggest.legal rule only"
categories = ["saas-connector"]

[connector_policy]
department = "legal"
allowed_egress_hosts = ["notes.example.test"]
write_gated_tools = [
  { tool = "notes.comments.reply", capability = "docs.suggest.legal", artifact_dir = "departments/legal/outbox/notes" },
]
"#;

    fn record<'s>(sets: &'s CapabilitySets, name: &str) -> &'s CapabilityRecord {
        sets.get(name).unwrap_or_else(|| panic!("{name} is derived"))
    }

    fn names<'s>(records: impl Iterator<Item = &'s CapabilityRecord>) -> Vec<&'s str> {
        records.map(|record| record.name.as_str()).collect()
    }

    fn tiers(record: &CapabilityRecord) -> Vec<ConnectorTier> {
        record.tiers.iter().copied().collect()
    }

    const R: ConnectorTier = ConnectorTier::ReadOnly;
    const W: ConnectorTier = ConnectorTier::WriteGated;

    #[test]
    fn segments_replace_dashes_in_connector_names_and_dots_in_tool_names() {
        assert_eq!(
            connector_segment("cms-social-publisher"),
            "cms_social_publisher"
        );
        assert_eq!(connector_segment("legal"), "legal");
        assert_eq!(
            tool_segment("wordpress.posts.publish"),
            "wordpress_posts_publish"
        );
        assert_eq!(
            tool_segment("stripe.radar.early_fraud_warnings.list"),
            "stripe_radar_early_fraud_warnings_list"
        );
        assert_eq!(tool_segment("notion.search"), "notion_search");
    }

    #[test]
    fn connector_and_tool_capabilities_append_the_segments_to_the_top_level_name() {
        assert_eq!(
            connector_set_capability("ledger.read", "xero-accounting"),
            "ledger.read.xero_accounting"
        );
        assert_eq!(
            operation_capability(
                "xero-accounting",
                "ledger.read",
                "xero.reports.profit_and_loss"
            ),
            "ledger.read.xero_accounting.xero_reports_profit_and_loss"
        );
        assert_eq!(
            operation_capability("stripe-finance", "payments.read", "stripe.balance.get"),
            "payments.read.stripe_finance.stripe_balance_get"
        );
        // A write.
        assert_eq!(
            operation_capability(
                "cms-social-publisher",
                "cms.publish.public",
                "wordpress.posts.publish"
            ),
            "cms.publish.public.cms_social_publisher.wordpress_posts_publish"
        );
        // Five segments under a three-segment top level.
        let reply = crate::capability::operation_capability(
            "google-workspace-docs",
            "docs.suggest.legal",
            "gdocs.comments.reply",
        );
        assert_eq!(
            reply,
            "docs.suggest.legal.google_workspace_docs.gdocs_comments_reply"
        );
        assert_eq!(reply.split('.').count(), 5);
        assert_eq!(
            crate::capability::connector_set_capability("docs.suggest.legal", "legal"),
            "docs.suggest.legal.legal"
        );
    }

    /// The read table paragraph: 15 connector capabilities and 64 tool
    /// capabilities under the 13 read and local capabilities (62 reads and 2
    /// local calls), over the eleven built-in manifests.
    #[test]
    fn the_builtin_read_and_local_capabilities_have_the_sections_connector_and_tool_counts() {
        let (catalog, _cache) = catalog();
        let connectors = builtin_connectors(&catalog);
        assert_eq!(connectors.len(), 11);
        let sets = derive_capability_sets(connectors);
        let read_tier = |record: &&CapabilityRecord| {
            crate::connector_capability::is_read_tier_class(record.class())
        };
        let level = |level| {
            sets.records()
                .filter(move |record| record.level == level)
                .filter(read_tier)
                .count()
        };
        assert_eq!(level(CapabilityLevel::Top), 13);
        assert_eq!(level(CapabilityLevel::Connector), 15);
        assert_eq!(level(CapabilityLevel::Tool), 64);
        let local = sets
            .records()
            .filter(|record| record.level == CapabilityLevel::Tool)
            .filter(|record| record.class() == CapabilityClass::Local)
            .count();
        assert_eq!(local, 2);
        assert_eq!(
            names(sets.members("ledger.read")),
            [
                "ledger.read.quickbooks_accounting",
                "ledger.read.xero_accounting"
            ]
        );
        let ledger = record(&sets, "ledger.read");
        assert_eq!(ledger.level, CapabilityLevel::Top);
        assert_eq!(ledger.member_of, None);
        assert_eq!(tiers(ledger), [R, W]);
        assert_eq!(
            tiers(record(&sets, "ledger.read.quickbooks_accounting")),
            [W]
        );
        assert_eq!(tiers(record(&sets, "ledger.read.xero_accounting")), [R]);
        // The first row of the read table, and a tool of it.
        let stripe = record(&sets, "payments.read.stripe_finance");
        assert_eq!(stripe.members.len(), 10);
        let balance = record(&sets, "payments.read.stripe_finance.stripe_balance_get");
        assert_eq!(balance.level, CapabilityLevel::Tool);
        assert_eq!(balance.top_level.name, "payments.read");
        assert_eq!(
            balance.member_of.as_deref(),
            Some("payments.read.stripe_finance")
        );
        assert_eq!(balance.extension.as_deref(), Some("stripe-finance"));
        assert_eq!(balance.tool.as_deref(), Some("stripe.balance.get"));
        assert_eq!(balance.class(), CapabilityClass::Read);
        assert_eq!(balance.bundle(), RequestCategory::SpendApprove);
        assert_eq!(balance.default_cancel_window_seconds(), 0);
        assert!(balance.limit_fields().is_empty());
        assert_eq!(balance.family(), "payments");
        assert_eq!(tiers(balance), [R]);
        assert!(balance.members.is_empty());
        assert_eq!(balance.refines, None);
    }

    /// `cms.read.cms_social_publisher` is one connector capability for the
    /// two `cms.read` rows, and spans both tiers by itself.
    #[test]
    fn the_cms_read_connector_capability_of_the_publisher_spans_both_tiers() {
        let (catalog, _cache) = catalog();
        let sets = derive_capability_sets(builtin_connectors(&catalog));
        assert_eq!(
            names(sets.members("cms.read")),
            ["cms.read.cms_social_publisher"]
        );
        let cms = record(&sets, "cms.read.cms_social_publisher");
        assert_eq!(cms.level, CapabilityLevel::Connector);
        assert_eq!(cms.member_of.as_deref(), Some("cms.read"));
        assert_eq!(cms.extension.as_deref(), Some("cms-social-publisher"));
        assert_eq!(cms.tool, None);
        assert_eq!(tiers(cms), [R, W]);
        assert!(!cms.has_webhook_dispatch);
        assert_eq!(
            names(sets.members("cms.read.cms_social_publisher")),
            [
                "cms.read.cms_social_publisher.webflow_items_list",
                "cms.read.cms_social_publisher.wordpress_posts_list"
            ]
        );
        assert_eq!(
            tiers(record(
                &sets,
                "cms.read.cms_social_publisher.webflow_items_list"
            )),
            [R]
        );
        assert_eq!(
            tiers(record(
                &sets,
                "cms.read.cms_social_publisher.wordpress_posts_list"
            )),
            [W]
        );
    }

    /// A write's connector capability is the set of its connector's tools
    /// under it, and takes the write's class, bundle, cancel window and limit
    /// fields.
    #[test]
    fn a_builtin_write_set_holds_each_of_its_connectors_tools() {
        let (catalog, _cache) = catalog();
        let sets = derive_capability_sets(builtin_connectors(&catalog));
        let publish = record(&sets, "cms.publish.public.cms_social_publisher");
        assert_eq!(
            names(sets.members(&publish.name)),
            [
                "cms.publish.public.cms_social_publisher.webflow_items_publish",
                "cms.publish.public.cms_social_publisher.wordpress_posts_publish"
            ]
        );
        assert_eq!(tiers(publish), [W]);
        let wordpress = record(
            &sets,
            "cms.publish.public.cms_social_publisher.wordpress_posts_publish",
        );
        assert_eq!(wordpress.class(), CapabilityClass::Outward);
        assert_eq!(wordpress.bundle(), RequestCategory::PublicationApprove);
        assert_eq!(wordpress.default_cancel_window_seconds(), 600);
        assert!(wordpress.limit_fields().is_empty());
        assert_eq!(tiers(wordpress), [W]);
        // A write with the amount fields passes them to its members.
        let refund = record(
            &sets,
            "payments.refund.stripe_finance.stripe_refunds_create",
        );
        assert_eq!(refund.limit_fields(), [LimitField::Amount]);
        assert_eq!(
            record(&sets, "payments.refund.stripe_finance").limit_fields(),
            [LimitField::Amount]
        );
        // Every write the built-in manifests run in a tier has its connector
        // and tool capabilities. The spec gives no count for writes (they
        // change as M4 to M6 move tools into the write tier), so the oracle
        // is the manifests' rules themselves. The tools that wait on
        // decisions P and O are in no tier and derive nothing.
        let writes = |level| {
            sets.records()
                .filter(|record| record.level == level)
                .filter(|record| !crate::connector_capability::is_read_tier_class(record.class()))
                .map(|record| record.name.clone())
                .collect::<BTreeSet<_>>()
        };
        let (connector_writes, tool_writes) = expected_write_members(&builtin_connectors(&catalog));
        assert!(!tool_writes.is_empty());
        assert_eq!(writes(CapabilityLevel::Connector), connector_writes);
        assert_eq!(writes(CapabilityLevel::Tool), tool_writes);
        assert!(sets.get("cms.draft.create").is_none());
        assert!(sets.get("docs.suggest").is_none());
    }

    /// An `escalate` capability has members of its own, for the rule's tool,
    /// in the rule's tier.
    #[test]
    fn an_escalate_capability_creates_its_own_connector_and_tool_capabilities() {
        let docs = manifest(DOCS);
        let sets = derive_capability_sets([&docs]);
        assert_eq!(
            names(sets.members("docs.suggest.google_workspace_docs")),
            ["docs.suggest.google_workspace_docs.gdocs_comments_reply"]
        );
        assert_eq!(
            names(sets.members("docs.suggest.legal.google_workspace_docs")),
            [
                "docs.suggest.legal.google_workspace_docs.gdocs_comments_reply",
                "docs.suggest.legal.google_workspace_docs.gdocs_legal_notes_create"
            ]
        );
        let legal_reply = record(
            &sets,
            "docs.suggest.legal.google_workspace_docs.gdocs_comments_reply",
        );
        assert_eq!(legal_reply.top_level.name, "docs.suggest.legal");
        assert_eq!(legal_reply.tool.as_deref(), Some("gdocs.comments.reply"));
        assert_eq!(legal_reply.bundle(), RequestCategory::LegalApprove);
        assert_eq!(tiers(legal_reply), [W]);
        assert_eq!(
            tiers(record(&sets, "docs.suggest.legal")),
            [W],
            "a top-level record's tiers are its members'"
        );
    }

    /// A connector capability with a webhook and no tool has no members; its
    /// one operation is the dispatch, in the read tier.
    #[test]
    fn a_webhook_only_connector_capability_has_no_members_and_runs_in_the_read_tier() {
        let docs = manifest(DOCS);
        let sets = derive_capability_sets([&docs]);
        let contracts = record(&sets, "contracts.read.google_workspace_docs");
        assert!(contracts.has_webhook_dispatch);
        assert!(contracts.members.is_empty());
        assert_eq!(tiers(contracts), [R]);
        assert_eq!(
            names(sets.members("contracts.read")),
            ["contracts.read.google_workspace_docs"]
        );
        // A connector capability with tools and no webhook has no dispatch.
        assert!(!record(&sets, "docs.read.google_workspace_docs").has_webhook_dispatch);
        let entry = contracts.registry_entry();
        assert!(entry.has_trigger_operation);
        assert_eq!(entry.tiers, ["read_only"]);
    }

    /// A member of a capability that refines P refines P's member with the
    /// same connector (and tool) segments, as the spec's example.
    #[test]
    fn a_member_of_a_refinement_refines_the_matching_member_of_its_parent() {
        let docs = manifest(DOCS);
        let sets = derive_capability_sets([&docs]);
        assert_eq!(
            record(
                &sets,
                "docs.suggest.legal.google_workspace_docs.gdocs_comments_reply"
            )
            .refines
            .as_deref(),
            Some("docs.suggest.google_workspace_docs.gdocs_comments_reply")
        );
        assert_eq!(
            record(&sets, "docs.suggest.legal.google_workspace_docs").refines.as_deref(),
            Some("docs.suggest.google_workspace_docs")
        );
        assert_eq!(
            record(&sets, "docs.suggest.legal").refines.as_deref(),
            Some("docs.suggest")
        );
        // The parent's members refine nothing.
        assert_eq!(
            record(
                &sets,
                "docs.suggest.google_workspace_docs.gdocs_comments_reply"
            )
            .refines,
            None
        );
    }

    /// A member whose parent has no matching member refines nothing, at the
    /// tool level and at the connector level.
    #[test]
    fn a_member_whose_parents_matching_member_does_not_exist_refines_nothing() {
        let docs = manifest(DOCS);
        let legal = manifest(LEGAL_ONLY);
        let sets = derive_capability_sets([&docs, &legal]);
        assert_eq!(
            record(
                &sets,
                "docs.suggest.legal.google_workspace_docs.gdocs_legal_notes_create"
            )
            .refines,
            None
        );
        assert!(
            sets.get("docs.suggest.google_workspace_docs.gdocs_legal_notes_create")
                .is_none()
        );
        assert_eq!(
            record(&sets, "docs.suggest.legal.legal_notes").refines,
            None
        );
        assert_eq!(
            record(&sets, "docs.suggest.legal.legal_notes.notes_comments_reply").refines,
            None
        );
        assert!(sets.get("docs.suggest.legal_notes").is_none());
    }

    /// Every built-in connector obeys the "derived names" rule, through the
    /// manifest loader's own validation and on its own.
    #[test]
    fn the_builtin_connector_manifests_still_validate() {
        let (catalog, _cache) = catalog();
        for connector in builtin_connectors(&catalog) {
            connector
                .validate()
                .unwrap_or_else(|error| panic!("{}: {error}", connector.name));
            validate_derived_names(connector)
                .unwrap_or_else(|error| panic!("{}: {error}", connector.name));
        }
        let docs = manifest(DOCS);
        validate_derived_names(&docs).expect("the synthetic Docs connector's names are valid");
    }

    /// The registry entries of the derived names sit beside today's
    /// connector entries and the step capabilities with no clash, and every
    /// refinement resolves.
    #[test]
    fn the_registry_accepts_the_derived_entries_beside_the_connector_entries() {
        let (catalog, _cache) = catalog();
        let mut connectors = builtin_connectors(&catalog);
        let builtin_sets = derive_capability_sets(connectors.iter().copied());
        let entries = builtin_sets.registry_entries();
        let (connector_writes, tool_writes) = expected_write_members(&connectors);
        assert_eq!(
            entries.len(),
            15 + 64 + connector_writes.len() + tool_writes.len()
        );
        let registry = CapabilityRegistry::steps()
            .with(
                connector_registry_entries(connectors.iter().copied())
                    .into_iter()
                    .chain(entries),
            )
            .expect("the generic layer accepts the derived entries");
        let refund = registry
            .get("payments.refund.stripe_finance.stripe_refunds_create")
            .expect("registered");
        assert_eq!(refund.family, "payments");
        assert_eq!(refund.class, CapabilityClass::Spend);
        assert_eq!(refund.bundle, RequestCategory::SpendApprove);
        assert_eq!(refund.default_cancel_window_seconds, 600);
        assert_eq!(refund.limit_fields, [LimitField::Amount]);
        assert_eq!(refund.tiers, ["write_gated"]);
        assert_eq!(refund.refines, None);
        assert!(!refund.has_trigger_operation);
        let cms = registry.get("cms.read.cms_social_publisher").expect("registered");
        assert_eq!(cms.tiers, ["read_only", "write_gated"]);
        assert_eq!(cms.family, "cms");

        // With the synthetic Docs connector in place of the built-in one, the
        // refinements of the docs.suggest.legal members resolve too.
        connectors.retain(|manifest| manifest.name != "google-workspace-docs");
        let docs = manifest(DOCS);
        let legal = manifest(LEGAL_ONLY);
        connectors.push(&docs);
        connectors.push(&legal);
        let sets = derive_capability_sets(connectors.iter().copied());
        let registry = CapabilityRegistry::steps()
            .with(
                connector_registry_entries(connectors.iter().copied())
                    .into_iter()
                    .chain(sets.registry_entries()),
            )
            .expect("the generic layer accepts the derived entries");
        assert_eq!(
            registry
                .get("docs.suggest.legal.google_workspace_docs.gdocs_comments_reply")
                .and_then(|entry| entry.refines.as_deref()),
            Some("docs.suggest.google_workspace_docs.gdocs_comments_reply")
        );
        // The top-level records are not re-registered.
        assert!(
            sets.registry_entries()
                .iter()
                .all(|entry| { connector_capability(&entry.name).is_none() })
        );
    }
}
