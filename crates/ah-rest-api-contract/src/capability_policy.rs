// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The capability policy (`specs/Interactive-Login-Requests.md` APR-AREQ7 to
//! APR-AREQ11): the registry of capabilities, the workspace policy that gives
//! each operation an effect (`unattended`, `approval` or `denied`) per context,
//! the presets, the organization cap, and the pure resolution the server and
//! the Connector Tool Gateway's snapshot share.
//!
//! Nothing here reads a store or a clock: the server loads the records and
//! hands them in, so the precedence of APR-AREQ7 is tested here as tables
//! (`resolve_effect_follows_the_precedence`,
//! `one_capability_in_two_tiers_gets_two_effects`).
//!
//! # Precedence (APR-AREQ7)
//!
//! For an operation O of capability C in context X, the workspace effect is
//! the first of:
//!
//! 1. the entry keyed by C, if it sets X;
//! 2. the strictest of the shorthand entries (`family:`, `class:`, `bundle:`,
//!    `tier:`) that match O and set X;
//! 3. the `*` entry, if it sets X;
//! 4. the preset's effect for O in X, by rules 1 to 3 over its own entries;
//! 5. `approval`.
//!
//! A capability R that refines P and has no entry of its own takes the stricter
//! of its own effect (rules 2 to 5) and P's for the same operation. The
//! organization cap (APR-AREQ9), which resolves by rules 1 to 3 with no preset,
//! then makes the effect no looser than the cap's.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::approvals::{Capability, CapabilityLimits};
use crate::org::RequestCategory;

/// The server capability (HCC-AREQ2) that announces the policy layer's routes.
pub const CAPABILITY_POLICY_SERVER_CAPABILITY: &str = "capability-policy.effects";

/// The cancel window of a capability that changes or sends something outside
/// Agent Harbor, when neither its entry nor its registry entry names one.
pub const OUTSIDE_CANCEL_WINDOW_SECONDS: u64 = 600;

/// The tiers a connector operation runs in (`specs/Department-SaaS-Connectors.md`:
/// `read_only_tools` and `write_gated_tools`; a forbidden tool is refused
/// before any lookup, so it has no tier here).
pub const KNOWN_TIERS: [&str; 2] = ["read_only", "write_gated"];

/// The family of the step capabilities of APR-AREQ4.
pub const STEP_FAMILY: &str = "step";

// =============================================================================
// Vocabulary
// =============================================================================

/// How consequential a capability's step is (APR-AREQ7), least to most.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum CapabilityClass {
    /// Reads an outside system's data into Agent Harbor and changes nothing.
    Read,
    /// Is computed inside Agent Harbor and sends nothing out.
    Local,
    /// Creates something unpublished outside, which commits nothing.
    Draft,
    /// Changes something outside that only the organization sees.
    Record,
    /// Reaches someone outside the organization.
    Outward,
    /// Commits money.
    Spend,
    /// Binds the organization to a third party.
    Binding,
}

impl CapabilityClass {
    /// Every class, least consequential first.
    pub const ALL: [CapabilityClass; 7] = [
        CapabilityClass::Read,
        CapabilityClass::Local,
        CapabilityClass::Draft,
        CapabilityClass::Record,
        CapabilityClass::Outward,
        CapabilityClass::Spend,
        CapabilityClass::Binding,
    ];

    /// The wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            CapabilityClass::Read => "read",
            CapabilityClass::Local => "local",
            CapabilityClass::Draft => "draft",
            CapabilityClass::Record => "record",
            CapabilityClass::Outward => "outward",
            CapabilityClass::Spend => "spend",
            CapabilityClass::Binding => "binding",
        }
    }

    /// The class spelled `raw`.
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|class| class.as_str() == raw)
    }

    /// Whether a step of this class changes or sends nothing outside Agent
    /// Harbor: it takes no limit fields and its default cancel window is `0`
    /// (APR-AREQ4, APR-AREQ9).
    pub fn is_inside(self) -> bool {
        matches!(self, CapabilityClass::Read | CapabilityClass::Local)
    }

    /// The default cancel window of a capability of this class (APR-AREQ9).
    pub fn default_cancel_window_seconds(self) -> u64 {
        if self.is_inside() {
            0
        } else {
            OUTSIDE_CANCEL_WINDOW_SECONDS
        }
    }

    /// Whether making a capability of this class `unattended` needs the
    /// person's confirmation of APR-AREQ6 (APR-AREQ10).
    pub fn needs_os_confirmation_to_be_unattended(self) -> bool {
        matches!(self, CapabilityClass::Spend | CapabilityClass::Binding)
    }
}

/// What the policy does with an operation (APR-AREQ7). Ordered from the
/// loosest to the strictest, so `max` is the stricter of two.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    /// Taken without a person, within the entry's limits.
    Unattended,
    /// Waits for a person, unless a session grant covers it.
    #[default]
    Approval,
    /// Refused; no request is raised and no grant or person lets it through.
    Denied,
}

impl Effect {
    /// The wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Effect::Unattended => "unattended",
            Effect::Approval => "approval",
            Effect::Denied => "denied",
        }
    }
}

impl fmt::Display for Effect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Who asks for a step (APR-AREQ7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum PolicyContext {
    /// A step an agent session asks for.
    Session,
    /// An operation the server performs itself for a trigger with no session.
    Trigger,
}

impl PolicyContext {
    /// Both contexts.
    pub const ALL: [PolicyContext; 2] = [PolicyContext::Session, PolicyContext::Trigger];

    /// The wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            PolicyContext::Session => "session",
            PolicyContext::Trigger => "trigger",
        }
    }
}

/// A kind of limit a capability's step can be held to (APR-AREQ9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum LimitField {
    /// `maxPerStepMinor`, `periodCap` and their `currency`: the step commits
    /// an amount.
    Amount,
    /// `counterparties`: the step has a counterparty or payee.
    Counterparties,
    /// `sites`: the step is taken on a site.
    Sites,
    /// `templates`: the step is a message Agent Harbor can render.
    Templates,
}

impl LimitField {
    /// The wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            LimitField::Amount => "amount",
            LimitField::Counterparties => "counterparties",
            LimitField::Sites => "sites",
            LimitField::Templates => "templates",
        }
    }

    /// The limit fields `limits` sets.
    pub fn set_in(limits: &CapabilityLimits) -> Vec<LimitField> {
        let mut out = Vec::new();
        if limits.max_per_step_minor.is_some()
            || limits.period_cap.is_some()
            || limits.currency.is_some()
        {
            out.push(LimitField::Amount);
        }
        if !limits.counterparties.is_empty() {
            out.push(LimitField::Counterparties);
        }
        if !limits.sites.is_empty() {
            out.push(LimitField::Sites);
        }
        if !limits.templates.is_empty() {
            out.push(LimitField::Templates);
        }
        out
    }
}

// =============================================================================
// The registry
// =============================================================================

/// One capability of the closed registry Agent Harbor owns (APR-AREQ7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RegistryEntry {
    /// Its name: a step capability's (`pay`) or a dotted connector
    /// capability's (`cms.draft.create`).
    pub name: String,
    /// The first segment of a dotted name; `step` for a step capability.
    pub family: String,
    /// Its class.
    pub class: CapabilityClass,
    /// Its built-in bundle: the category a person needs to approve its step
    /// (`publication.approve`, `spend.approve` or `legal.approve`).
    #[cfg_attr(feature = "utoipa", schema(value_type = String))]
    pub bundle: RequestCategory,
    /// The capability it refines, whose effect it can never be looser than.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refines: Option<String>,
    /// The cancel window of a step the policy settles when its entry names
    /// none.
    pub default_cancel_window_seconds: u64,
    /// The limit fields that can apply to its step.
    pub limit_fields: Vec<LimitField>,
    /// The tiers its operations run in: empty for a step capability, which has
    /// no attributes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tiers: Vec<String>,
    /// Whether it has a trigger operation; a `trigger` value has no effect on
    /// one that has none.
    #[serde(default)]
    pub has_trigger_operation: bool,
}

impl RegistryEntry {
    /// The entry of a step capability of APR-AREQ4.
    pub fn for_step(capability: Capability) -> Self {
        let class = capability.class();
        Self {
            name: capability.name().to_string(),
            family: STEP_FAMILY.to_string(),
            class,
            bundle: capability.category(),
            refines: None,
            default_cancel_window_seconds: class.default_cancel_window_seconds(),
            limit_fields: capability.limit_fields().to_vec(),
            tiers: Vec::new(),
            has_trigger_operation: false,
        }
    }

    /// The operations to resolve for this capability: one per tier, or one
    /// with no tier.
    pub fn operations(&self) -> Vec<Operation<'_>> {
        if self.tiers.is_empty() {
            vec![Operation::of(&self.name)]
        } else {
            self.tiers.iter().map(|tier| Operation::in_tier(&self.name, tier)).collect()
        }
    }

    /// The contexts in which this capability has an operation.
    pub fn contexts(&self) -> Vec<PolicyContext> {
        if self.has_trigger_operation {
            PolicyContext::ALL.to_vec()
        } else {
            vec![PolicyContext::Session]
        }
    }
}

/// The family of the dotted capability `name`: its first segment.
pub fn family_of(name: &str) -> &str {
    name.split('.').next().unwrap_or(name)
}

impl Capability {
    /// Its name in the registry and in policy keys (`pay`, `message_new`).
    pub fn name(self) -> &'static str {
        match self {
            Capability::SolveCaptcha => "solve_captcha",
            Capability::MessageApproved => "message_approved",
            Capability::MessageNew => "message_new",
            Capability::AcceptOffer => "accept_offer",
            Capability::AcceptTransferToken => "accept_transfer_token",
            Capability::Pay => "pay",
            Capability::Sign => "sign",
        }
    }

    /// The step capability named `name`.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|capability| capability.name() == name)
    }

    /// Its class (APR-AREQ7): messages and captchas reach outside, offers,
    /// transfers and payments commit money, a signature binds.
    pub fn class(self) -> CapabilityClass {
        match self {
            Capability::SolveCaptcha | Capability::MessageApproved | Capability::MessageNew => {
                CapabilityClass::Outward
            }
            Capability::AcceptOffer | Capability::AcceptTransferToken | Capability::Pay => {
                CapabilityClass::Spend
            }
            Capability::Sign => CapabilityClass::Binding,
        }
    }

    /// The limit fields that apply to its step: what
    /// [`CapabilityLimits::covers`] can check for it.
    pub fn limit_fields(self) -> &'static [LimitField] {
        match self {
            Capability::SolveCaptcha => &[LimitField::Sites],
            Capability::MessageApproved => &[LimitField::Counterparties, LimitField::Templates],
            Capability::MessageNew => &[LimitField::Templates],
            Capability::AcceptOffer | Capability::AcceptTransferToken | Capability::Pay => &[
                LimitField::Amount,
                LimitField::Counterparties,
                LimitField::Sites,
            ],
            Capability::Sign => &[LimitField::Counterparties, LimitField::Sites],
        }
    }
}

/// The closed registry of capabilities (APR-AREQ7). Agent Harbor owns it: the
/// step capabilities are built in, and the connector capabilities are added by
/// Department SaaS Connectors' registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct CapabilityRegistry {
    /// Every capability, by name.
    entries: BTreeMap<String, RegistryEntry>,
}

impl Default for CapabilityRegistry {
    fn default() -> Self {
        Self::steps()
    }
}

impl CapabilityRegistry {
    /// The registry of the seven step capabilities of APR-AREQ4.
    pub fn steps() -> Self {
        Self {
            entries: Capability::ALL
                .into_iter()
                .map(|capability| {
                    (
                        capability.name().to_string(),
                        RegistryEntry::for_step(capability),
                    )
                })
                .collect(),
        }
    }

    /// This registry with `extra` capabilities added. Refused when a name is
    /// taken or malformed, a family is not the name's first segment, a bundle
    /// is not an approval category, a refined capability is unknown or forms a
    /// cycle, or a tier is unknown.
    pub fn with(mut self, extra: impl IntoIterator<Item = RegistryEntry>) -> Result<Self, String> {
        for entry in extra {
            if entry.name.is_empty()
                || !entry
                    .name
                    .split('.')
                    .all(|segment| !segment.is_empty() && segment.bytes().all(name_byte))
            {
                return Err(format!("'{}' is not a capability name", entry.name));
            }
            if entry.family != family_of(&entry.name) {
                return Err(format!(
                    "capability '{}' must be of family '{}'",
                    entry.name,
                    family_of(&entry.name)
                ));
            }
            if !APPROVAL_BUNDLES.contains(&entry.bundle) {
                return Err(format!(
                    "capability '{}' has bundle {}, which is not an approval category",
                    entry.name,
                    entry.bundle.as_str()
                ));
            }
            if let Some(tier) =
                entry.tiers.iter().find(|tier| !KNOWN_TIERS.contains(&tier.as_str()))
            {
                return Err(format!(
                    "capability '{}' names unknown tier '{tier}'",
                    entry.name
                ));
            }
            if self.entries.contains_key(&entry.name) {
                return Err(format!("capability '{}' is registered twice", entry.name));
            }
            self.entries.insert(entry.name.clone(), entry);
        }
        for entry in self.entries.values() {
            let mut seen = BTreeSet::new();
            let mut at = entry;
            while let Some(parent) = &at.refines {
                if !seen.insert(at.name.clone()) {
                    return Err(format!("capability '{}' refines itself", entry.name));
                }
                at = self.entries.get(parent).ok_or_else(|| {
                    format!("capability '{}' refines unknown '{parent}'", at.name)
                })?;
            }
        }
        Ok(self)
    }

    /// The capability named `name`.
    pub fn get(&self, name: &str) -> Option<&RegistryEntry> {
        self.entries.get(name)
    }

    /// Every capability, by name.
    pub fn entries(&self) -> impl Iterator<Item = &RegistryEntry> {
        self.entries.values()
    }

    /// Whether some capability is of `family`.
    pub fn has_family(&self, family: &str) -> bool {
        self.entries.values().any(|entry| entry.family == family)
    }
}

fn name_byte(byte: u8) -> bool {
    byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' || byte == b'-'
}

/// The built-in bundles: the categories an approval of a step needs.
pub const APPROVAL_BUNDLES: [RequestCategory; 3] = [
    RequestCategory::PublicationApprove,
    RequestCategory::SpendApprove,
    RequestCategory::LegalApprove,
];

/// One operation to resolve: a capability and the attributes Agent Harbor
/// knows about the step (APR-AREQ7). Today the only attribute is a connector
/// tool's tier; a step capability has none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Operation<'a> {
    /// The capability.
    pub capability: &'a str,
    /// The tier of the connector tool, when it is one.
    pub tier: Option<&'a str>,
}

impl<'a> Operation<'a> {
    /// An operation with no attributes.
    pub fn of(capability: &'a str) -> Self {
        Self {
            capability,
            tier: None,
        }
    }

    /// An operation of a connector tool in `tier`.
    pub fn in_tier(capability: &'a str, tier: &'a str) -> Self {
        Self {
            capability,
            tier: Some(tier),
        }
    }
}

// =============================================================================
// Keys, entries, presets
// =============================================================================

/// What a policy entry is keyed by (APR-AREQ7).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PolicyKey {
    /// Every operation of that capability.
    Capability(String),
    /// Every operation of a capability of that family.
    Family(String),
    /// Every operation of a capability of that class.
    Class(CapabilityClass),
    /// Every operation of a capability of that built-in bundle.
    Bundle(RequestCategory),
    /// Every operation whose tier is that one (connector tools only).
    Tier(String),
    /// Every operation.
    All,
}

impl PolicyKey {
    /// Parse a key as written in a policy, without checking it against a
    /// registry ([`PolicyKey::check`] does).
    pub fn parse(raw: &str) -> Result<Self, String> {
        let raw = raw.trim();
        if raw == "*" {
            return Ok(PolicyKey::All);
        }
        let Some((kind, value)) = raw.split_once(':') else {
            if raw.is_empty() {
                return Err("an empty policy key".to_string());
            }
            return Ok(PolicyKey::Capability(raw.to_string()));
        };
        if value.is_empty() {
            return Err(format!("policy key '{raw}' names nothing after '{kind}:'"));
        }
        match kind {
            "family" => Ok(PolicyKey::Family(value.to_string())),
            "class" => CapabilityClass::parse(value)
                .map(PolicyKey::Class)
                .ok_or_else(|| format!("policy key '{raw}': '{value}' is not a class")),
            "bundle" => RequestCategory::parse(value)
                .filter(|category| APPROVAL_BUNDLES.contains(category))
                .map(PolicyKey::Bundle)
                .ok_or_else(|| {
                    format!(
                        "policy key '{raw}': the bundle must be publication.approve, spend.approve or legal.approve"
                    )
                }),
            "tier" => Ok(PolicyKey::Tier(value.to_string())),
            other => Err(format!(
                "policy key '{raw}': '{other}:' is not a key kind (family:, class:, bundle:, tier:)"
            )),
        }
    }

    /// Check the key against `registry`: a capability, a family or a tier it
    /// does not know is refused, so a typo cannot silently match nothing.
    pub fn check(&self, registry: &CapabilityRegistry) -> Result<(), String> {
        match self {
            PolicyKey::Capability(name) if registry.get(name).is_none() => {
                Err(format!("'{name}' is not a capability of the registry"))
            }
            PolicyKey::Family(family) if !registry.has_family(family) => {
                Err(format!("no capability is of family '{family}'"))
            }
            PolicyKey::Tier(tier) if !KNOWN_TIERS.contains(&tier.as_str()) => {
                Err(format!("'{tier}' is not a tier (read_only, write_gated)"))
            }
            _ => Ok(()),
        }
    }

    /// Whether this is a shorthand key (rule 2 of the precedence).
    pub fn is_shorthand(&self) -> bool {
        matches!(
            self,
            PolicyKey::Family(_) | PolicyKey::Class(_) | PolicyKey::Bundle(_) | PolicyKey::Tier(_)
        )
    }

    /// Whether the key matches operation `op` of capability `entry`.
    pub fn matches(&self, entry: &RegistryEntry, op: Operation<'_>) -> bool {
        match self {
            PolicyKey::Capability(name) => *name == entry.name,
            PolicyKey::Family(family) => *family == entry.family,
            PolicyKey::Class(class) => *class == entry.class,
            PolicyKey::Bundle(bundle) => *bundle == entry.bundle,
            PolicyKey::Tier(tier) => op.tier == Some(tier.as_str()),
            PolicyKey::All => true,
        }
    }

    /// Whether the key can match some operation of capability `entry`.
    pub fn matches_capability(&self, entry: &RegistryEntry) -> bool {
        match self {
            PolicyKey::Tier(tier) => entry.tiers.iter().any(|own| own == tier),
            other => other.matches(entry, Operation::of(&entry.name)),
        }
    }
}

impl fmt::Display for PolicyKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PolicyKey::Capability(name) => f.write_str(name),
            PolicyKey::Family(family) => write!(f, "family:{family}"),
            PolicyKey::Class(class) => write!(f, "class:{}", class.as_str()),
            PolicyKey::Bundle(bundle) => write!(f, "bundle:{}", bundle.as_str()),
            PolicyKey::Tier(tier) => write!(f, "tier:{tier}"),
            PolicyKey::All => f.write_str("*"),
        }
    }
}

/// The effect of an entry, for both contexts or for each (APR-AREQ7).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct EffectSetting {
    /// The effect in both contexts, unless `session` or `trigger` names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect: Option<Effect>,
    /// The effect in the `session` context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<Effect>,
    /// The effect in the `trigger` context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<Effect>,
}

impl EffectSetting {
    /// One effect for both contexts.
    pub fn both(effect: Effect) -> Self {
        Self {
            effect: Some(effect),
            ..Self::default()
        }
    }

    /// The effect this sets in `context`, if it sets one.
    pub fn in_context(&self, context: PolicyContext) -> Option<Effect> {
        match context {
            PolicyContext::Session => self.session,
            PolicyContext::Trigger => self.trigger,
        }
        .or(self.effect)
    }

    /// Whether it sets an effect in some context.
    pub fn sets_any(&self) -> bool {
        self.effect.is_some() || self.session.is_some() || self.trigger.is_some()
    }
}

/// One entry of a workspace policy (APR-AREQ7): its effect, and for an
/// `unattended` effect the limits within which it covers a step and the
/// cancel window a settled step waits.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PolicyEntry {
    /// Its effect.
    #[serde(flatten)]
    pub setting: EffectSetting,
    /// The limits an `unattended` step must stay within (amounts in minor
    /// units of the named currency).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<CapabilityLimits>,
    /// Seconds a step the policy settles waits, announced, before it runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_window_seconds: Option<u64>,
}

impl PolicyEntry {
    /// An entry with `effect` in both contexts and nothing else.
    pub fn effect(effect: Effect) -> Self {
        Self {
            setting: EffectSetting::both(effect),
            ..Self::default()
        }
    }
}

/// One entry of an organization cap (APR-AREQ9): per key the loosest effect a
/// workspace may set, and optionally bounds on an entry's limits and a minimum
/// cancel window.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CapEntry {
    /// The loosest effect a workspace may set.
    #[serde(flatten)]
    pub setting: EffectSetting,
    /// The bounds an entry's limits must stay within.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<CapabilityLimits>,
    /// A step's cancel window is raised to at least this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_cancel_window_seconds: Option<u64>,
}

/// A workspace policy's entries, by key as written.
pub type PolicyEffects = BTreeMap<String, PolicyEntry>;

/// An organization cap's entries, by key as written.
pub type PolicyCap = BTreeMap<String, CapEntry>;

/// The presets Agent Harbor owns (APR-AREQ8), each leaving unattended
/// everything the one before it does.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum Preset {
    /// Every step waits for a person.
    ApproveAll,
    /// What Agent Harbor did before the policy layer.
    #[default]
    Standard,
    /// Every read runs alone; every change outside waits.
    UnattendedReads,
    /// Also unpublished drafts.
    UnattendedDrafts,
    /// Also changes only the organization sees.
    UnattendedInternal,
    /// Every step runs without a person.
    UnattendedAll,
}

impl Preset {
    /// Every preset, the strictest first.
    pub const ALL: [Preset; 6] = [
        Preset::ApproveAll,
        Preset::Standard,
        Preset::UnattendedReads,
        Preset::UnattendedDrafts,
        Preset::UnattendedInternal,
        Preset::UnattendedAll,
    ];

    /// The wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Preset::ApproveAll => "approve-all",
            Preset::Standard => "standard",
            Preset::UnattendedReads => "unattended-reads",
            Preset::UnattendedDrafts => "unattended-drafts",
            Preset::UnattendedInternal => "unattended-internal",
            Preset::UnattendedAll => "unattended-all",
        }
    }

    /// One line on what it does, for the preset list.
    pub fn description(self) -> &'static str {
        match self {
            Preset::ApproveAll => {
                "Every step waits for a person: every read, draft, message, payment, poll and webhook dispatch"
            }
            Preset::Standard => "What Agent Harbor did before the policy layer",
            Preset::UnattendedReads => "Every read runs alone; every change outside waits",
            Preset::UnattendedDrafts => "As unattended-reads, and also unpublished drafts",
            Preset::UnattendedInternal => {
                "As unattended-drafts, and also changes only the organization sees"
            }
            Preset::UnattendedAll => {
                "Fully unattended: every step runs without a person, including messages, offers, payments and signatures; each change outside is announced and waits its cancel window"
            }
        }
    }

    /// Its entries, applied to both contexts.
    pub fn entries(self) -> Vec<(PolicyKey, Effect)> {
        use CapabilityClass as C;
        use Effect::{Approval, Unattended};
        let class = |class: C| (PolicyKey::Class(class), Unattended);
        match self {
            Preset::ApproveAll => vec![(PolicyKey::All, Approval)],
            Preset::Standard => vec![
                (PolicyKey::Tier("read_only".to_string()), Unattended),
                (PolicyKey::Tier("write_gated".to_string()), Approval),
            ],
            Preset::UnattendedReads => {
                vec![class(C::Read), class(C::Local), (PolicyKey::All, Approval)]
            }
            Preset::UnattendedDrafts => vec![
                class(C::Read),
                class(C::Local),
                class(C::Draft),
                (PolicyKey::All, Approval),
            ],
            Preset::UnattendedInternal => vec![
                class(C::Read),
                class(C::Local),
                class(C::Draft),
                class(C::Record),
                (PolicyKey::All, Approval),
            ],
            Preset::UnattendedAll => vec![(PolicyKey::All, Unattended)],
        }
    }

    /// Its entries in the shape of a policy's.
    pub fn policy_effects(self) -> PolicyEffects {
        self.entries()
            .into_iter()
            .map(|(key, effect)| (key.to_string(), PolicyEntry::effect(effect)))
            .collect()
    }
}

/// A preset as `GET /api/v1/capability-policy/presets` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PresetDescription {
    /// Its name.
    pub name: Preset,
    /// What it does.
    pub description: String,
    /// Its entries.
    pub effects: BTreeMap<String, PolicyEntry>,
}

impl PresetDescription {
    /// Every preset, described.
    pub fn all() -> Vec<Self> {
        Preset::ALL
            .into_iter()
            .map(|preset| Self {
                name: preset,
                description: preset.description().to_string(),
                effects: preset.policy_effects(),
            })
            .collect()
    }
}

// =============================================================================
// Resolution
// =============================================================================

/// Where an effect came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum EffectSource {
    /// An entry of the workspace policy.
    Entry {
        /// Its key as written.
        key: String,
    },
    /// An entry of the preset.
    Preset {
        /// The preset.
        preset: Preset,
        /// The preset's key.
        key: String,
    },
    /// No entry matched: the final rule, `approval`.
    Default,
    /// The effect of the capability it refines, which was stricter.
    Refines {
        /// The refined capability.
        capability: String,
        /// Where that capability's effect came from (another source; an
        /// object in the schema, which cannot describe the recursion).
        #[cfg_attr(feature = "utoipa", schema(value_type = Object))]
        from: Box<EffectSource>,
    },
    /// A `deny` spec of the session narrowed an `unattended` capability to
    /// `approval` for that session (APR-AREQ9 rule 4).
    SessionDeny {
        /// What narrowed it (`grant 12`, `workspace default`).
        by: String,
    },
    /// An organization cap, which was stricter.
    Cap {
        /// Which cap (`org` for the organization record, `org-config` for
        /// the org configuration's `[org.capability_policy.cap]`, `workspace-file`
        /// for a tightening in a workspace or repository file).
        layer: String,
        /// The cap's key.
        key: String,
    },
}

impl fmt::Display for EffectSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EffectSource::Entry { key } => write!(f, "entry {key}"),
            EffectSource::Preset { preset, key } => write!(f, "preset {} ({key})", preset.as_str()),
            EffectSource::Default => f.write_str("default"),
            EffectSource::Refines { capability, from } => write!(f, "refines {capability}: {from}"),
            EffectSource::SessionDeny { by } => write!(f, "session deny ({by})"),
            EffectSource::Cap { layer, key } => write!(f, "cap {layer} ({key})"),
        }
    }
}

/// The effect of one operation in one context, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolution {
    /// The effect.
    pub effect: Effect,
    /// Where it came from.
    pub source: EffectSource,
    /// The workspace entry whose limits and cancel window govern a step this
    /// effect settles: the admin's entry that decided the workspace effect,
    /// when one did (a preset's entries carry no limits).
    pub entry_key: Option<String>,
}

/// A workspace policy as the resolution reads it.
#[derive(Debug, Clone, Copy)]
pub struct PolicyRef<'a> {
    /// The preset.
    pub preset: Preset,
    /// The admin's entries.
    pub effects: &'a PolicyEffects,
}

/// One cap layer as the resolution reads it.
#[derive(Debug, Clone, Copy)]
pub struct CapRef<'a> {
    /// Its name in an [`EffectSource::Cap`].
    pub layer: &'a str,
    /// Its entries.
    pub entries: &'a PolicyCap,
}

/// Rules 1 to 3 of the precedence over `entries`: the effect the entries give
/// operation `op` of `entry` in `context`, and the key that gave it.
fn match_rules<'k, S>(
    entries: impl Iterator<Item = (&'k PolicyKey, S)>,
    entry: &RegistryEntry,
    op: Operation<'_>,
    context: PolicyContext,
) -> Option<(Effect, &'k PolicyKey)>
where
    S: Fn(PolicyContext) -> Option<Effect>,
{
    let mut exact = None;
    let mut shorthand: Option<(Effect, &PolicyKey)> = None;
    let mut all = None;
    for (key, setting) in entries {
        if !key.matches(entry, op) {
            continue;
        }
        let Some(effect) = setting(context) else {
            continue;
        };
        match key {
            PolicyKey::Capability(_) => exact = Some((effect, key)),
            PolicyKey::All => all = Some((effect, key)),
            _ => {
                // The strictest shorthand wins; among equally strict ones the
                // first in key order, so the source named is deterministic.
                if shorthand.is_none_or(|(held, _)| effect > held) {
                    shorthand = Some((effect, key));
                }
            }
        }
    }
    exact.or(shorthand).or(all)
}

/// Parsed entries of a policy, with their settings.
fn parsed<V>(raw: &BTreeMap<String, V>) -> Vec<(PolicyKey, &str, &V)> {
    raw.iter()
        .filter_map(|(key, value)| {
            PolicyKey::parse(key).ok().map(|parsed| (parsed, key.as_str(), value))
        })
        .collect()
}

/// The workspace effect (rules 1 to 5, and the refinement rule) of `op` in
/// `context`, before any cap.
fn workspace_effect(
    registry: &CapabilityRegistry,
    policy: PolicyRef<'_>,
    entry: &RegistryEntry,
    op: Operation<'_>,
    context: PolicyContext,
    depth: usize,
) -> Resolution {
    let admin = parsed(policy.effects);
    let has_own_entry = admin.iter().any(|(key, _, value)| {
        matches!(key, PolicyKey::Capability(name) if *name == entry.name)
            && value.setting.in_context(context).is_some()
    });
    let own = match match_rules(
        admin.iter().map(|(key, _, value)| (key, move |c| value.setting.in_context(c))),
        entry,
        op,
        context,
    ) {
        Some((effect, key)) => {
            let written = admin
                .iter()
                .find(|(parsed, _, _)| parsed == key)
                .map(|(_, raw, _)| raw.to_string())
                .unwrap_or_else(|| key.to_string());
            Resolution {
                effect,
                source: EffectSource::Entry {
                    key: written.clone(),
                },
                entry_key: Some(written),
            }
        }
        None => {
            let preset_entries = policy.preset.entries();
            match match_rules(
                preset_entries.iter().map(|(key, effect)| (key, move |_| Some(*effect))),
                entry,
                op,
                context,
            ) {
                Some((effect, key)) => Resolution {
                    effect,
                    source: EffectSource::Preset {
                        preset: policy.preset,
                        key: key.to_string(),
                    },
                    entry_key: None,
                },
                None => Resolution {
                    effect: Effect::Approval,
                    source: EffectSource::Default,
                    entry_key: None,
                },
            }
        }
    };
    // A refinement is never looser than what it refines, unless the admin
    // wrote an entry for the refinement itself.
    let Some(parent) = entry.refines.as_deref().and_then(|name| registry.get(name)) else {
        return own;
    };
    if has_own_entry || depth > 16 {
        return own;
    }
    let parent_op = Operation {
        capability: &parent.name,
        tier: op.tier,
    };
    let inherited = workspace_effect(registry, policy, parent, parent_op, context, depth + 1);
    if inherited.effect > own.effect {
        Resolution {
            effect: inherited.effect,
            source: EffectSource::Refines {
                capability: parent.name.clone(),
                from: Box::new(inherited.source),
            },
            entry_key: None,
        }
    } else {
        own
    }
}

/// The effect a cap layer gives `op` in `context` (rules 1 to 3, no preset);
/// `None` when no entry of the cap matches, so the operation is not capped.
pub fn cap_effect(
    cap: &PolicyCap,
    entry: &RegistryEntry,
    op: Operation<'_>,
    context: PolicyContext,
) -> Option<(Effect, String)> {
    let parsed = parsed(cap);
    match_rules(
        parsed.iter().map(|(key, _, value)| (key, move |c| value.setting.in_context(c))),
        entry,
        op,
        context,
    )
    .map(|(effect, key)| {
        let written = parsed
            .iter()
            .find(|(parsed, _, _)| parsed == key)
            .map(|(_, raw, _)| raw.to_string())
            .unwrap_or_else(|| key.to_string());
        (effect, written)
    })
}

/// The effect of operation `op` in `context` under `policy`, made no looser
/// than every cap in `caps` (APR-AREQ7, APR-AREQ9). Refused when `op` names a
/// capability the registry does not hold.
pub fn resolve_effect(
    registry: &CapabilityRegistry,
    policy: PolicyRef<'_>,
    caps: &[CapRef<'_>],
    op: Operation<'_>,
    context: PolicyContext,
) -> Result<Resolution, String> {
    let entry = registry
        .get(op.capability)
        .ok_or_else(|| format!("'{}' is not a capability of the registry", op.capability))?;
    let mut resolution = workspace_effect(registry, policy, entry, op, context, 0);
    for cap in caps {
        if let Some((effect, key)) = cap_effect(cap.entries, entry, op, context) {
            if effect > resolution.effect {
                resolution = Resolution {
                    effect,
                    source: EffectSource::Cap {
                        layer: cap.layer.to_string(),
                        key,
                    },
                    // A capped step is not settled by the workspace entry.
                    entry_key: None,
                };
            }
        }
    }
    Ok(resolution)
}

/// The cancel window of a step settled under `entry` of capability
/// `capability`: the entry's, or the capability's default, raised to the
/// strictest minimum of the caps that match it (APR-AREQ9).
pub fn cancel_window_seconds(
    capability: &RegistryEntry,
    entry: Option<&PolicyEntry>,
    caps: &[CapRef<'_>],
    op: Operation<'_>,
) -> u64 {
    let own = entry
        .and_then(|entry| entry.cancel_window_seconds)
        .unwrap_or(capability.default_cancel_window_seconds);
    let parsed_caps: Vec<_> = caps.iter().map(|cap| parsed(cap.entries)).collect();
    let minimum = parsed_caps
        .iter()
        .flat_map(|entries| entries.iter())
        .filter(|(key, _, _)| key.matches(capability, op))
        .filter_map(|(_, _, value)| value.min_cancel_window_seconds)
        .max()
        .unwrap_or(0);
    own.max(minimum)
}

// =============================================================================
// Effective policy and changes
// =============================================================================

/// The effect of one operation in one context, as the effective policy and
/// `GET /api/v1/capabilities?workspace=` serve it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ContextEffect {
    /// The effect.
    pub effect: Effect,
    /// Where it came from.
    pub source: EffectSource,
}

/// The effective effects of one operation: a capability, and its tier when it
/// is a connector tool's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OperationEffect {
    /// The capability.
    pub capability: String,
    /// The tier, for a connector tool's operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    /// Its class.
    pub class: CapabilityClass,
    /// The effect in the `session` context.
    pub session: ContextEffect,
    /// The effect in the `trigger` context, when the capability has a trigger
    /// operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<ContextEffect>,
}

/// Every operation of `registry` resolved under `policy` and `caps`.
pub fn effective_effects(
    registry: &CapabilityRegistry,
    policy: PolicyRef<'_>,
    caps: &[CapRef<'_>],
) -> Vec<OperationEffect> {
    let mut out = Vec::new();
    for entry in registry.entries() {
        for op in entry.operations() {
            let resolve = |context| {
                resolve_effect(registry, policy, caps, op, context).map(|resolution| {
                    ContextEffect {
                        effect: resolution.effect,
                        source: resolution.source,
                    }
                })
            };
            let Ok(session) = resolve(PolicyContext::Session) else {
                continue;
            };
            let trigger = if entry.has_trigger_operation {
                resolve(PolicyContext::Trigger).ok()
            } else {
                None
            };
            out.push(OperationEffect {
                capability: entry.name.clone(),
                tier: op.tier.map(str::to_string),
                class: entry.class,
                session,
                trigger,
            });
        }
    }
    out
}

/// A capability whose effective effect a policy change changes, in one
/// context (APR-AREQ10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct EffectChange {
    /// The capability.
    pub capability: String,
    /// The tier, for a connector tool's operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    /// The context.
    pub context: PolicyContext,
    /// The effect before.
    pub before: Effect,
    /// The effect after.
    pub after: Effect,
}

/// Every operation and context whose effect differs between `before` and
/// `after`.
pub fn effect_changes(before: &[OperationEffect], after: &[OperationEffect]) -> Vec<EffectChange> {
    let mut out = Vec::new();
    for new in after {
        let Some(old) = before
            .iter()
            .find(|old| old.capability == new.capability && old.tier == new.tier)
        else {
            continue;
        };
        let pairs = [
            (
                PolicyContext::Session,
                Some(&old.session),
                Some(&new.session),
            ),
            (
                PolicyContext::Trigger,
                old.trigger.as_ref(),
                new.trigger.as_ref(),
            ),
        ];
        for (context, was, now) in pairs {
            if let (Some(was), Some(now)) = (was, now) {
                if was.effect != now.effect {
                    out.push(EffectChange {
                        capability: new.capability.clone(),
                        tier: new.tier.clone(),
                        context,
                        before: was.effect,
                        after: now.effect,
                    });
                }
            }
        }
    }
    out
}

/// One capability as `GET /api/v1/capabilities` lists it: its registry entry,
/// and with `?workspace=` its effective effects per tier and context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CapabilitySummary {
    /// The registry entry.
    #[serde(flatten)]
    pub entry: RegistryEntry,
    /// Its effects under the named workspace's policy, one per operation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effects: Vec<OperationEffect>,
}

/// Query of `GET /api/v1/capabilities`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CapabilityListQuery {
    /// Resolve the effects under this workspace's policy (`ws_<ULID>`, or
    /// `default` for the tenant default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// Only this family.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    /// Only this class.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
}

/// One operation of a session's effective policy (APR-AREQ11): its effect in
/// the `session` context and where it came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionOperationEffect {
    /// The capability.
    pub capability: String,
    /// The tier, for a connector tool's operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    /// Its class.
    pub class: CapabilityClass,
    /// The effect for this session.
    pub effect: Effect,
    /// Where it came from.
    pub source: EffectSource,
}

/// `GET /api/v1/sessions/{id}/capability-policy`: what a session's own agent
/// credential, and the Connector Tool Gateway acting for it, may read of the
/// policy (APR-AREQ11). No remaining budget, no grant of another session, no
/// audit entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionEffectivePolicy {
    /// The session.
    pub session_id: String,
    /// The workspace it runs for; absent when it runs for none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// Whether its workspace has no policy of its own and uses the tenant
    /// default.
    #[serde(default)]
    pub inherited: bool,
    /// The revision of the policy in force.
    pub revision: u64,
    /// The preset of that policy.
    pub preset: Preset,
    /// Each step capability's effect, and each connector capability's per
    /// tier.
    pub operations: Vec<SessionOperationEffect>,
    /// Entries of the session's workspace files that were ignored: looser
    /// than the policy, or unreadable (APR-AREQ10).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// `POST /api/v1/capability-policy/{scope}/preview`: what a change would do,
/// for the WebUI's review step (APR-AREQ11).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PolicyPreview {
    /// The change as it would be audited, with every effective change.
    pub change: crate::approvals::PolicyChangeRecord,
    /// How saving it confirms the person (APR-AREQ6): `os` (the server asks
    /// the operating system) or `passkey` (a hosted deployment); absent when
    /// it needs no confirmation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation: Option<String>,
    /// The unattended entries with no limits: uncapped, which the WebUI says
    /// before it saves (APR-AREQ9).
    #[serde(default)]
    pub uncapped: Vec<String>,
}

/// One pending request a loosening would let the policy settle (APR-AREQ10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PendingSettlement {
    /// The approval request.
    pub request_id: String,
    /// What it does.
    pub summary: String,
    /// The capabilities it is taken under.
    pub capabilities: Vec<String>,
    /// Whether the person asking may approve it: holds every category it
    /// needs, and a spend envelope that covers it.
    pub approvable: bool,
    /// Why not, when not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why_not: Option<String>,
}

/// Body of `POST /api/v1/capability-policy/{scope}/pending-settlements`: the
/// pending requests the caller selected to approve; nothing else is settled.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SettlePendingRequests {
    /// The approval request ids, each one the policy in force would settle.
    pub request_ids: Vec<String>,
}

/// `GET|POST /api/v1/capability-policy/workspace/pending-settlements`: the
/// pending requests the policy in force would settle, and, after a `POST`,
/// those settled as the admin's own approvals.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PendingSettlements {
    /// The policy revision they were judged under.
    pub revision: u64,
    /// The requests.
    pub items: Vec<PendingSettlement>,
    /// After a `POST`: the requests approved, each recorded as the admin's own
    /// approval (`decision.kind = person`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub settled: Vec<String>,
}

// =============================================================================
// Validation of a policy write (APR-AREQ9)
// =============================================================================

/// Check a workspace policy's entries against `registry` and `caps`, as a write
/// does before anything is stored (APR-AREQ9): every key is known and sets an
/// effect; limits only where a matched capability can take them, never on a
/// read or local capability; amounts in a named currency; and no capability of
/// class `spend` resolves to `unattended` in either context without a per-step
/// cap and a period cap on the entry that makes it so. The message names the
/// capability and the key.
pub fn validate_policy(
    registry: &CapabilityRegistry,
    policy: PolicyRef<'_>,
    caps: &[CapRef<'_>],
) -> Result<(), String> {
    for (raw, value) in policy.effects {
        let key = PolicyKey::parse(raw)?;
        key.check(registry)?;
        if !value.setting.sets_any() {
            return Err(format!("entry '{raw}' sets no effect"));
        }
        if let Some(limits) = &value.limits {
            check_limits_apply(registry, &key, raw, limits)?;
        }
    }
    for entry in registry.entries().filter(|entry| entry.class == CapabilityClass::Spend) {
        for op in entry.operations() {
            for context in entry.contexts() {
                let resolution = resolve_effect(registry, policy, caps, op, context)?;
                if resolution.effect != Effect::Unattended {
                    continue;
                }
                let decided = resolution
                    .entry_key
                    .as_deref()
                    .and_then(|key| policy.effects.get(key).map(|value| (key, value)));
                let capped = decided.is_some_and(|(_, value)| {
                    value.limits.as_ref().is_some_and(|limits| {
                        limits.max_per_step_minor.is_some()
                            && limits.period_cap.is_some()
                            && limits.currency.as_deref().is_some_and(|c| !c.trim().is_empty())
                    })
                });
                if !capped {
                    let key = match (&decided, &resolution.source) {
                        (Some((key, _)), _) => (*key).to_string(),
                        (None, EffectSource::Preset { preset, key }) => {
                            format!("{key} of preset {}", preset.as_str())
                        }
                        (None, source) => source.to_string(),
                    };
                    return Err(format!(
                        "capability '{}' (class spend) would be unattended in the {} context through '{key}' without a per-step cap and a period cap in a named currency on that entry",
                        entry.name,
                        context.as_str()
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Check that every limit field `limits` sets applies to some capability `key`
/// matches, and that `key` matches some capability that takes limits at all.
fn check_limits_apply(
    registry: &CapabilityRegistry,
    key: &PolicyKey,
    raw: &str,
    limits: &CapabilityLimits,
) -> Result<(), String> {
    let set = LimitField::set_in(limits);
    if set.is_empty() {
        return Ok(());
    }
    let matched: Vec<&RegistryEntry> =
        registry.entries().filter(|entry| key.matches_capability(entry)).collect();
    let takers: Vec<&RegistryEntry> =
        matched.iter().copied().filter(|entry| !entry.class.is_inside()).collect();
    if takers.is_empty() {
        return Err(format!(
            "entry '{raw}' has limits, but it matches only read or local capabilities, which take none"
        ));
    }
    for field in set {
        if !takers.iter().any(|entry| entry.limit_fields.contains(&field)) {
            return Err(format!(
                "entry '{raw}' sets the {} limit, which no capability it matches can take",
                field.as_str()
            ));
        }
    }
    let amounts = limits.max_per_step_minor.is_some() || limits.period_cap.is_some();
    if amounts && limits.currency.as_deref().is_none_or(|c| c.trim().is_empty()) {
        return Err(format!(
            "entry '{raw}' caps amounts without naming their currency"
        ));
    }
    if let Some(period) = limits.period_cap {
        if period.window_seconds == 0 {
            return Err(format!(
                "entry '{raw}' has a period cap over a period of 0 s"
            ));
        }
    }
    Ok(())
}

/// Check an organization cap's entries against `registry`.
pub fn validate_cap(registry: &CapabilityRegistry, cap: &PolicyCap) -> Result<(), String> {
    for (raw, value) in cap {
        let key = PolicyKey::parse(raw)?;
        key.check(registry)?;
        if !value.setting.sets_any()
            && value.limits.is_none()
            && value.min_cancel_window_seconds.is_none()
        {
            return Err(format!("cap entry '{raw}' sets nothing"));
        }
    }
    Ok(())
}

/// Check that an entry's limits stay within every cap bound that matches the
/// capability (APR-AREQ9).
pub fn limits_within_caps(
    capability: &RegistryEntry,
    op: Operation<'_>,
    limits: &CapabilityLimits,
    caps: &[CapRef<'_>],
) -> Result<(), String> {
    for cap in caps {
        for (key, raw, value) in parsed(cap.entries) {
            if !key.matches(capability, op) {
                continue;
            }
            if let Some(bounds) = &value.limits {
                limits
                    .within(bounds)
                    .map_err(|why| format!("{} cap '{raw}': {why}", cap.layer))?;
            }
        }
    }
    Ok(())
}

// =============================================================================
// JSON merge patch (RFC 7396)
// =============================================================================

/// Apply `patch` to `target` as a JSON merge patch (RFC 7396,
/// <https://www.rfc-editor.org/rfc/rfc7396>): an object merges member by
/// member, `null` removes a member, anything else replaces.
pub fn merge_patch(target: &mut serde_json::Value, patch: &serde_json::Value) {
    let serde_json::Value::Object(patch) = patch else {
        *target = patch.clone();
        return;
    };
    if !target.is_object() {
        *target = serde_json::Value::Object(serde_json::Map::new());
    }
    let serde_json::Value::Object(map) = target else {
        return;
    };
    for (name, value) in patch {
        if value.is_null() {
            map.remove(name);
        } else {
            merge_patch(
                map.entry(name.clone()).or_insert(serde_json::Value::Null),
                value,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approvals::PeriodCap;

    fn effects(entries: &[(&str, PolicyEntry)]) -> PolicyEffects {
        entries.iter().map(|(key, entry)| (key.to_string(), entry.clone())).collect()
    }

    fn per_context(session: Option<Effect>, trigger: Option<Effect>) -> PolicyEntry {
        PolicyEntry {
            setting: EffectSetting {
                effect: None,
                session,
                trigger,
            },
            ..PolicyEntry::default()
        }
    }

    fn cap(entries: &[(&str, Effect)]) -> PolicyCap {
        entries
            .iter()
            .map(|(key, effect)| {
                (
                    key.to_string(),
                    CapEntry {
                        setting: EffectSetting::both(*effect),
                        ..CapEntry::default()
                    },
                )
            })
            .collect()
    }

    fn connector(
        name: &str,
        class: CapabilityClass,
        tiers: &[&str],
        refines: Option<&str>,
    ) -> RegistryEntry {
        RegistryEntry {
            name: name.to_string(),
            family: family_of(name).to_string(),
            class,
            bundle: RequestCategory::PublicationApprove,
            refines: refines.map(str::to_string),
            default_cancel_window_seconds: class.default_cancel_window_seconds(),
            limit_fields: if class.is_inside() {
                Vec::new()
            } else {
                vec![LimitField::Sites]
            },
            tiers: tiers.iter().map(|tier| tier.to_string()).collect(),
            has_trigger_operation: class == CapabilityClass::Read,
        }
    }

    fn registry() -> CapabilityRegistry {
        CapabilityRegistry::steps()
            .with([
                connector(
                    "cms.posts.read",
                    CapabilityClass::Read,
                    &["read_only", "write_gated"],
                    None,
                ),
                connector(
                    "cms.draft.create",
                    CapabilityClass::Draft,
                    &["write_gated"],
                    None,
                ),
                connector(
                    "cms.draft.create_scheduled",
                    CapabilityClass::Draft,
                    &["write_gated"],
                    Some("cms.draft.create"),
                ),
            ])
            .expect("a valid registry")
    }

    fn resolve(
        policy: PolicyRef<'_>,
        caps: &[CapRef<'_>],
        capability: &str,
        tier: Option<&str>,
        context: PolicyContext,
    ) -> Resolution {
        resolve_effect(
            &registry(),
            policy,
            caps,
            Operation { capability, tier },
            context,
        )
        .expect("a known capability")
    }

    fn session_effect(
        policy: PolicyRef<'_>,
        caps: &[CapRef<'_>],
        capability: &str,
        tier: Option<&str>,
    ) -> Effect {
        resolve(policy, caps, capability, tier, PolicyContext::Session).effect
    }

    /// Table tests of the precedence of APR-AREQ7.
    #[test]
    fn resolve_effect_follows_the_precedence() {
        use Effect::{Approval, Denied, Unattended};
        let none: &[CapRef<'_>] = &[];

        // The exact entry beats every shorthand and `*`.
        let written = effects(&[
            ("pay", PolicyEntry::effect(Approval)),
            ("class:spend", PolicyEntry::effect(Denied)),
            ("*", PolicyEntry::effect(Denied)),
        ]);
        let policy = PolicyRef {
            preset: Preset::UnattendedAll,
            effects: &written,
        };
        let pay = resolve(policy, none, "pay", None, PolicyContext::Session);
        assert_eq!(pay.effect, Approval);
        assert_eq!(pay.source, EffectSource::Entry { key: "pay".into() });
        assert_eq!(pay.entry_key.as_deref(), Some("pay"));

        // Disagreeing shorthands resolve to the stricter, whatever their order.
        let written = effects(&[
            ("bundle:spend.approve", PolicyEntry::effect(Unattended)),
            ("class:spend", PolicyEntry::effect(Denied)),
            ("family:step", PolicyEntry::effect(Approval)),
        ]);
        let policy = PolicyRef {
            preset: Preset::Standard,
            effects: &written,
        };
        let offer = resolve(policy, none, "accept_offer", None, PolicyContext::Session);
        assert_eq!(offer.effect, Denied);
        assert_eq!(
            offer.source,
            EffectSource::Entry {
                key: "class:spend".into()
            }
        );
        // A shorthand beats `*`.
        let written = effects(&[
            ("*", PolicyEntry::effect(Denied)),
            ("class:outward", PolicyEntry::effect(Unattended)),
        ]);
        let policy = PolicyRef {
            preset: Preset::Standard,
            effects: &written,
        };
        assert_eq!(
            session_effect(policy, none, "message_new", None),
            Unattended
        );
        assert_eq!(session_effect(policy, none, "sign", None), Denied);

        // `*` beats the preset.
        let written = effects(&[("*", PolicyEntry::effect(Approval))]);
        let policy = PolicyRef {
            preset: Preset::UnattendedAll,
            effects: &written,
        };
        let solve = resolve(policy, none, "solve_captcha", None, PolicyContext::Session);
        assert_eq!(solve.effect, Approval);
        assert_eq!(solve.source, EffectSource::Entry { key: "*".into() });

        // The preset beats the final approval, and its entries carry no
        // entry key (they have no limits).
        let empty = PolicyEffects::new();
        let policy = PolicyRef {
            preset: Preset::UnattendedAll,
            effects: &empty,
        };
        let solve = resolve(policy, none, "solve_captcha", None, PolicyContext::Session);
        assert_eq!(solve.effect, Unattended);
        assert_eq!(
            solve.source,
            EffectSource::Preset {
                preset: Preset::UnattendedAll,
                key: "*".into()
            }
        );
        assert_eq!(solve.entry_key, None);
        // Under `standard` a step capability (no tier) falls to approval.
        let policy = PolicyRef {
            preset: Preset::Standard,
            effects: &empty,
        };
        for capability in Capability::ALL {
            let resolution = resolve(
                policy,
                none,
                capability.name(),
                None,
                PolicyContext::Session,
            );
            assert_eq!(resolution.effect, Approval, "{capability:?}");
            assert_eq!(resolution.source, EffectSource::Default, "{capability:?}");
        }

        // A refinement is never looser than what it refines, unless the admin
        // wrote an entry for it.
        let written = effects(&[
            ("cms.draft.create", PolicyEntry::effect(Approval)),
            ("class:draft", PolicyEntry::effect(Unattended)),
        ]);
        let policy = PolicyRef {
            preset: Preset::Standard,
            effects: &written,
        };
        let refined = resolve(
            policy,
            none,
            "cms.draft.create_scheduled",
            Some("write_gated"),
            PolicyContext::Session,
        );
        assert_eq!(refined.effect, Approval);
        assert!(
            matches!(refined.source, EffectSource::Refines { ref capability, .. } if capability == "cms.draft.create")
        );
        let written = effects(&[
            ("cms.draft.create", PolicyEntry::effect(Approval)),
            (
                "cms.draft.create_scheduled",
                PolicyEntry::effect(Unattended),
            ),
        ]);
        let policy = PolicyRef {
            preset: Preset::Standard,
            effects: &written,
        };
        assert_eq!(
            session_effect(
                policy,
                none,
                "cms.draft.create_scheduled",
                Some("write_gated")
            ),
            Unattended
        );

        // The cap makes a looser workspace effect stricter, and never a
        // stricter one looser.
        let written = effects(&[("*", PolicyEntry::effect(Unattended))]);
        let policy = PolicyRef {
            preset: Preset::Standard,
            effects: &written,
        };
        let org = cap(&[("sign", Approval), ("message_new", Unattended)]);
        let caps = [CapRef {
            layer: "org",
            entries: &org,
        }];
        let sign = resolve(policy, &caps, "sign", None, PolicyContext::Session);
        assert_eq!(sign.effect, Approval);
        assert_eq!(
            sign.source,
            EffectSource::Cap {
                layer: "org".into(),
                key: "sign".into()
            }
        );
        assert_eq!(sign.entry_key, None);
        let written_denied = effects(&[("message_new", PolicyEntry::effect(Denied))]);
        let policy = PolicyRef {
            preset: Preset::Standard,
            effects: &written_denied,
        };
        assert_eq!(session_effect(policy, &caps, "message_new", None), Denied);
        // Of two caps that match, the stricter applies.
        let team = cap(&[("class:outward", Denied)]);
        let policy = PolicyRef {
            preset: Preset::UnattendedAll,
            effects: &empty,
        };
        let both = [
            CapRef {
                layer: "org",
                entries: &org,
            },
            CapRef {
                layer: "org-config",
                entries: &team,
            },
        ];
        assert_eq!(session_effect(policy, &both, "message_new", None), Denied);

        // Per-context values resolve separately.
        let written = effects(&[
            (
                "cms.posts.read",
                per_context(Some(Approval), Some(Unattended)),
            ),
            ("*", PolicyEntry::effect(Denied)),
        ]);
        let policy = PolicyRef {
            preset: Preset::Standard,
            effects: &written,
        };
        assert_eq!(
            resolve(
                policy,
                none,
                "cms.posts.read",
                Some("read_only"),
                PolicyContext::Session
            )
            .effect,
            Approval
        );
        assert_eq!(
            resolve(
                policy,
                none,
                "cms.posts.read",
                Some("read_only"),
                PolicyContext::Trigger
            )
            .effect,
            Unattended
        );
        // An entry that sets only the trigger context leaves the session
        // context to the next rule.
        let written = effects(&[
            ("cms.posts.read", per_context(None, Some(Unattended))),
            ("class:read", PolicyEntry::effect(Denied)),
        ]);
        let policy = PolicyRef {
            preset: Preset::Standard,
            effects: &written,
        };
        assert_eq!(
            resolve(
                policy,
                none,
                "cms.posts.read",
                Some("read_only"),
                PolicyContext::Session
            )
            .effect,
            Denied
        );
        assert_eq!(
            resolve(
                policy,
                none,
                "cms.posts.read",
                Some("read_only"),
                PolicyContext::Trigger
            )
            .effect,
            Unattended
        );
    }

    /// One capability with operations in two tiers gets an effect per tier
    /// (APR-AREQ7, APR-AREQ8).
    #[test]
    fn one_capability_in_two_tiers_gets_two_effects() {
        use Effect::{Approval, Unattended};
        let none: &[CapRef<'_>] = &[];
        let empty = PolicyEffects::new();
        let standard = PolicyRef {
            preset: Preset::Standard,
            effects: &empty,
        };
        assert_eq!(
            session_effect(standard, none, "cms.posts.read", Some("read_only")),
            Unattended
        );
        assert_eq!(
            session_effect(standard, none, "cms.posts.read", Some("write_gated")),
            Approval
        );
        // The effective policy lists one row per tier with those effects.
        let rows = effective_effects(&registry(), standard, none);
        let row = |tier: &str| {
            rows.iter()
                .find(|row| row.capability == "cms.posts.read" && row.tier.as_deref() == Some(tier))
                .unwrap_or_else(|| panic!("a row for tier {tier}"))
                .session
                .effect
        };
        assert_eq!(row("read_only"), Unattended);
        assert_eq!(row("write_gated"), Approval);

        // class:read = unattended added by the admin makes both unattended.
        let written = effects(&[("class:read", PolicyEntry::effect(Unattended))]);
        let policy = PolicyRef {
            preset: Preset::Standard,
            effects: &written,
        };
        assert_eq!(
            session_effect(policy, none, "cms.posts.read", Some("read_only")),
            Unattended
        );
        assert_eq!(
            session_effect(policy, none, "cms.posts.read", Some("write_gated")),
            Unattended
        );

        // An entry for the capability itself gives both the same effect.
        let written = effects(&[("cms.posts.read", PolicyEntry::effect(Approval))]);
        let policy = PolicyRef {
            preset: Preset::Standard,
            effects: &written,
        };
        assert_eq!(
            session_effect(policy, none, "cms.posts.read", Some("read_only")),
            Approval
        );
        assert_eq!(
            session_effect(policy, none, "cms.posts.read", Some("write_gated")),
            Approval
        );

        // A refinement is never looser than the capability for the same tier.
        let registry = registry()
            .with([connector(
                "cms.posts.read_private",
                CapabilityClass::Read,
                &["read_only", "write_gated"],
                Some("cms.posts.read"),
            )])
            .expect("registry");
        let written = effects(&[
            ("tier:write_gated", PolicyEntry::effect(Unattended)),
            ("cms.posts.read", PolicyEntry::effect(Approval)),
        ]);
        let policy = PolicyRef {
            preset: Preset::Standard,
            effects: &written,
        };
        for tier in KNOWN_TIERS {
            let effect = resolve_effect(
                &registry,
                policy,
                none,
                Operation::in_tier("cms.posts.read_private", tier),
                PolicyContext::Session,
            )
            .expect("known")
            .effect;
            assert_eq!(effect, Approval, "tier {tier}");
        }

        // A cap entry tier:read_only = approval makes the read-only operation
        // approval and leaves the other alone.
        let org = cap(&[("tier:read_only", Approval)]);
        let caps = [CapRef {
            layer: "org",
            entries: &org,
        }];
        let written = effects(&[("cms.posts.read", PolicyEntry::effect(Unattended))]);
        let policy = PolicyRef {
            preset: Preset::Standard,
            effects: &written,
        };
        assert_eq!(
            session_effect(policy, &caps, "cms.posts.read", Some("read_only")),
            Approval
        );
        assert_eq!(
            session_effect(policy, &caps, "cms.posts.read", Some("write_gated")),
            Unattended
        );
    }

    /// Each preset leaves unattended everything the one before it does
    /// (APR-AREQ8), for every capability and tier.
    #[test]
    fn presets_nest() {
        let none: &[CapRef<'_>] = &[];
        let empty = PolicyEffects::new();
        let registry = registry();
        let ladder = [
            Preset::ApproveAll,
            Preset::UnattendedReads,
            Preset::UnattendedDrafts,
            Preset::UnattendedInternal,
            Preset::UnattendedAll,
        ];
        for pair in ladder.windows(2) {
            let before = effective_effects(
                &registry,
                PolicyRef {
                    preset: pair[0],
                    effects: &empty,
                },
                none,
            );
            let after = effective_effects(
                &registry,
                PolicyRef {
                    preset: pair[1],
                    effects: &empty,
                },
                none,
            );
            for (old, new) in before.iter().zip(&after) {
                assert!(
                    new.session.effect <= old.session.effect,
                    "{:?} -> {:?}: {old:?} {new:?}",
                    pair[0],
                    pair[1]
                );
            }
        }
    }

    #[test]
    fn limits_and_spend_caps_are_checked_when_written() {
        let registry = registry();
        let none: &[CapRef<'_>] = &[];
        let check = |preset, written: &PolicyEffects| {
            validate_policy(
                &registry,
                PolicyRef {
                    preset,
                    effects: written,
                },
                none,
            )
        };
        let with_limits = |effect, limits: CapabilityLimits| PolicyEntry {
            setting: EffectSetting::both(effect),
            limits: Some(limits),
            cancel_window_seconds: None,
        };
        let caps_in = |currency: &str| CapabilityLimits {
            max_per_step_minor: Some(10_000),
            period_cap: Some(PeriodCap {
                max_minor: 100_000,
                window_seconds: 86_400,
            }),
            currency: Some(currency.to_string()),
            ..CapabilityLimits::default()
        };
        // Templates on pay: no capability it matches takes them.
        let templates = CapabilityLimits {
            templates: vec!["quote".into()],
            ..CapabilityLimits::default()
        };
        let written = effects(&[("pay", with_limits(Effect::Approval, templates.clone()))]);
        assert!(check(Preset::Standard, &written).unwrap_err().contains("templates"));
        // An amount on a capability with no amount.
        let written = effects(&[("sign", with_limits(Effect::Approval, caps_in("EUR")))]);
        assert!(check(Preset::Standard, &written).unwrap_err().contains("amount"));
        // Any limit on a read capability.
        let sites = CapabilityLimits {
            sites: vec!["example.test".into()],
            ..CapabilityLimits::default()
        };
        let written = effects(&[("cms.posts.read", with_limits(Effect::Unattended, sites))]);
        assert!(check(Preset::Standard, &written).unwrap_err().contains("read or local"));
        // An unknown key.
        let written = effects(&[("payy", PolicyEntry::effect(Effect::Approval))]);
        assert!(check(Preset::Standard, &written).is_err());

        // Unattended spend needs both caps, through any key.
        for (key, limits) in [
            ("pay", None),
            (
                "pay",
                Some(CapabilityLimits {
                    max_per_step_minor: Some(1),
                    currency: Some("EUR".into()),
                    ..CapabilityLimits::default()
                }),
            ),
            (
                "pay",
                Some(CapabilityLimits {
                    period_cap: Some(PeriodCap {
                        max_minor: 1,
                        window_seconds: 60,
                    }),
                    currency: Some("EUR".into()),
                    ..CapabilityLimits::default()
                }),
            ),
            ("class:spend", None),
            ("bundle:spend.approve", None),
            ("*", None),
        ] {
            let written = effects(&[(
                key,
                PolicyEntry {
                    setting: EffectSetting::both(Effect::Unattended),
                    limits,
                    cancel_window_seconds: None,
                },
            )]);
            let why = check(Preset::Standard, &written).unwrap_err();
            assert!(why.contains("spend") && why.contains(key), "{key}: {why}");
        }
        // unattended-all is refused until the spend class has both caps.
        let why = check(Preset::UnattendedAll, &PolicyEffects::new()).unwrap_err();
        assert!(why.contains("unattended-all"), "{why}");
        let written = effects(&[(
            "class:spend",
            with_limits(Effect::Unattended, caps_in("EUR")),
        )]);
        check(Preset::UnattendedAll, &written).expect("the spend class has both caps");
        // An unattended message entry with no limits is uncapped and accepted.
        let written = effects(&[("message_new", PolicyEntry::effect(Effect::Unattended))]);
        check(Preset::Standard, &written).expect("an uncapped outward entry");
    }

    #[test]
    fn keys_round_trip_and_unknown_ones_are_refused() {
        let registry = registry();
        for raw in [
            "pay",
            "family:cms",
            "class:spend",
            "bundle:legal.approve",
            "tier:read_only",
            "*",
        ] {
            let key = PolicyKey::parse(raw).expect(raw);
            assert_eq!(key.to_string(), raw);
            key.check(&registry).expect(raw);
        }
        for raw in ["", "class:big", "bundle:org.change", "tier:", "weird:x"] {
            assert!(PolicyKey::parse(raw).is_err(), "{raw}");
        }
        for raw in ["family:nope", "tier:fast", "nope"] {
            assert!(
                PolicyKey::parse(raw).expect(raw).check(&registry).is_err(),
                "{raw}"
            );
        }
    }

    #[test]
    fn merge_patch_follows_rfc_7396() {
        let mut target = serde_json::json!({"a": "b", "c": {"d": "e", "f": "g"}, "l": [1, 2]});
        merge_patch(
            &mut target,
            &serde_json::json!({"a": "z", "c": {"f": null}, "l": [3]}),
        );
        assert_eq!(
            target,
            serde_json::json!({"a": "z", "c": {"d": "e"}, "l": [3]})
        );
    }

    #[test]
    fn cancel_window_defaults_by_class_and_rises_to_the_cap() {
        let registry = registry();
        let read = registry.get("cms.posts.read").unwrap();
        let pay = registry.get("pay").unwrap();
        assert_eq!(
            cancel_window_seconds(
                read,
                None,
                &[],
                Operation::in_tier("cms.posts.read", "read_only")
            ),
            0
        );
        assert_eq!(
            cancel_window_seconds(pay, None, &[], Operation::of("pay")),
            600
        );
        let entry = PolicyEntry {
            cancel_window_seconds: Some(30),
            ..PolicyEntry::effect(Effect::Unattended)
        };
        let org: PolicyCap = [(
            "class:spend".to_string(),
            CapEntry {
                min_cancel_window_seconds: Some(120),
                ..CapEntry::default()
            },
        )]
        .into();
        let caps = [CapRef {
            layer: "org",
            entries: &org,
        }];
        assert_eq!(
            cancel_window_seconds(pay, Some(&entry), &caps, Operation::of("pay")),
            120
        );
    }
}
