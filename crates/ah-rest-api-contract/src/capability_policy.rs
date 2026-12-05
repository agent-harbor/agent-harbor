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
//! 1. the entry keyed by C, if it sets X, or else the entry of a capability
//!    set that contains C (its connector capability, then its top-level
//!    capability), walked as `specs/Department-SaaS-Connectors.md`
//!    § "Capability sets" → "How a set's entry applies" says: an exclusion
//!    stops the walk, and an entry whose `admitted` lacks C only tightens;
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
    /// Its level when it is a connector capability of a capability set
    /// (`specs/Department-SaaS-Connectors.md` § "Capability sets": `top`,
    /// `connector` or `tool`). Absent for a step capability of APR-AREQ4,
    /// which has no levels, and for an entry built without the set structure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<CapabilityLevel>,
    /// The set it is a direct member of: the top-level capability for a
    /// connector capability, the connector capability for a tool capability
    /// (the spec's `member_of`, serialised `memberOf` as every field here).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_of: Option<String>,
    /// For a capability set (a top-level or connector capability), its direct
    /// members, by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<String>,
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
            level: None,
            member_of: None,
            members: Vec::new(),
        }
    }

    /// Whether it is a capability set: a top-level or connector capability
    /// (§ "Capability sets"). Only an entry keyed by a set takes `exclude`
    /// and `admitted`.
    pub fn is_set(&self) -> bool {
        matches!(
            self.level,
            Some(CapabilityLevel::Top | CapabilityLevel::Connector)
        )
    }

    /// The capability sets that contain it, innermost first, each with the
    /// direct member of that set it belongs through: for a tool capability
    /// `[(its connector capability, itself), (its top-level capability, its
    /// connector capability)]`, for a connector capability `[(its top-level
    /// capability, itself)]`, and nothing otherwise.
    ///
    /// It reads only this entry: a connector capability is its top-level
    /// capability, a dot and one segment, which [`CapabilityRegistry::with`]
    /// checks, so a tool capability's top-level capability is its
    /// `member_of` without the last segment.
    pub fn containing_sets(&self) -> Vec<(&str, &str)> {
        let Some(parent) = self.member_of.as_deref() else {
            return Vec::new();
        };
        match self.level {
            Some(CapabilityLevel::Connector) => vec![(parent, self.name.as_str())],
            Some(CapabilityLevel::Tool) => {
                let mut out = vec![(parent, self.name.as_str())];
                if let Some((top, _)) = parent.rsplit_once('.') {
                    out.push((top, parent));
                }
                out
            }
            _ => Vec::new(),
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

    /// The operations whose capability is this entry itself, each with the
    /// contexts it runs in (§ "Capability sets", "Each operation's
    /// capability": an operation has the innermost level that names it).
    ///
    /// - A step capability, a tool capability and an entry built without the
    ///   set structure: [`Self::operations`] in [`Self::contexts`], as
    ///   before capability sets.
    /// - A top-level capability: none. Every call, poll and dispatch has a
    ///   connector or tool capability beneath it; its tiers only say what
    ///   its members run in.
    /// - A connector capability: its webhook dispatch, when it has one,
    ///   which runs in the `read_only` tier (§ "The tier attribute") as a
    ///   trigger operation; otherwise none (its tiers are its tools').
    ///
    /// The effective policy and the spend rule of APR-AREQ9 resolve these,
    /// so a set's entry gets no row and no spend check for an operation no
    /// call carries.
    pub fn own_operations(&self) -> Vec<(Operation<'_>, Vec<PolicyContext>)> {
        match self.level {
            Some(CapabilityLevel::Top) => Vec::new(),
            Some(CapabilityLevel::Connector) if self.has_trigger_operation => vec![(
                Operation::in_tier(&self.name, WEBHOOK_DISPATCH_TIER),
                vec![PolicyContext::Trigger],
            )],
            Some(CapabilityLevel::Connector) => Vec::new(),
            None | Some(CapabilityLevel::Tool) => {
                let contexts = self.contexts();
                self.operations().into_iter().map(|op| (op, contexts.clone())).collect()
            }
        }
    }

    /// Whether some operation has this capability itself
    /// ([`Self::own_operations`]).
    pub fn has_own_operations(&self) -> bool {
        !self.own_operations().is_empty()
    }

    /// A member that joins the set `self` after the policy was written: a
    /// connector capability of a top-level capability, a tool capability of
    /// a connector capability, with no entry of its own and admitted by no
    /// entry, so it resolves as a new connector or tool would (§ "When the
    /// store changes"). `None` when `self` is not a set.
    ///
    /// It runs in the set's tiers and contexts. It refines nothing: a
    /// refinement can only make it stricter, so leaving it out can only
    /// make the spend rule refuse more, never less.
    fn joining_member(&self) -> Option<RegistryEntry> {
        let level = match self.level {
            Some(CapabilityLevel::Top) => CapabilityLevel::Connector,
            Some(CapabilityLevel::Connector) => CapabilityLevel::Tool,
            _ => return None,
        };
        Some(RegistryEntry {
            // Not a capability name (`*` is no name byte), so no policy key
            // that validation accepts is keyed by it.
            name: format!("{}.*", self.name),
            family: self.family.clone(),
            class: self.class,
            bundle: self.bundle,
            refines: None,
            default_cancel_window_seconds: self.default_cancel_window_seconds,
            limit_fields: self.limit_fields.clone(),
            tiers: self.tiers.clone(),
            has_trigger_operation: self.has_trigger_operation,
            level: Some(level),
            member_of: Some(self.name.clone()),
            members: Vec::new(),
        })
    }
}

/// The tier of a webhook dispatch: it sends nothing to the provider
/// (`specs/Department-SaaS-Connectors.md` § "The tier attribute").
pub const WEBHOOK_DISPATCH_TIER: &str = "read_only";

/// The level of a connector capability in its capability sets
/// (`specs/Department-SaaS-Connectors.md` § "Capability sets: families,
/// connectors and tools", "The three levels").
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum CapabilityLevel {
    /// A family capability or a write's named capability: the set of its
    /// connector capabilities.
    Top,
    /// `<top-level capability>.<connector segment>`: the set of one
    /// connector's tool capabilities under it, and the capability of that
    /// connector's webhook dispatch.
    Connector,
    /// `<connector capability>.<tool segment>`: the capability of one tool's
    /// calls, and of a poll that names the tool.
    Tool,
}

impl CapabilityLevel {
    /// The wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            CapabilityLevel::Top => "top",
            CapabilityLevel::Connector => "connector",
            CapabilityLevel::Tool => "tool",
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
        for entry in self.entries.values() {
            self.check_set_structure(entry)?;
        }
        Ok(self)
    }

    /// Check the capability-set structure of `entry`
    /// (`specs/Department-SaaS-Connectors.md` § "Capability sets"): an entry
    /// with no level is in no set and has no members; a top-level capability
    /// is in no set; a connector capability is a member of a top-level
    /// capability, and a tool capability of a connector capability, whose
    /// name it is with one more segment, which lists it, and whose class,
    /// bundle, default cancel window and limit fields it takes; a tool
    /// capability has no members; and every member a set lists names that
    /// set as its own.
    fn check_set_structure(&self, entry: &RegistryEntry) -> Result<(), String> {
        let name = &entry.name;
        let Some(level) = entry.level else {
            if entry.member_of.is_some() || !entry.members.is_empty() {
                return Err(format!(
                    "capability '{name}' has no level, so it is in no capability set and has no members"
                ));
            }
            return Ok(());
        };
        match (level, entry.member_of.as_deref()) {
            (CapabilityLevel::Top, None) => {}
            (CapabilityLevel::Top, Some(set)) => {
                return Err(format!(
                    "top-level capability '{name}' names '{set}' as its set; a top-level capability is in none"
                ));
            }
            (_, None) => {
                return Err(format!(
                    "{} capability '{name}' names no set it is a member of",
                    level.as_str()
                ));
            }
            (_, Some(set_name)) => {
                let expected = if level == CapabilityLevel::Connector {
                    CapabilityLevel::Top
                } else {
                    CapabilityLevel::Connector
                };
                let set = self.entries.get(set_name).ok_or_else(|| {
                    format!(
                        "capability '{name}' is a member of '{set_name}', which is not registered"
                    )
                })?;
                if set.level != Some(expected) {
                    return Err(format!(
                        "{} capability '{name}' is a member of '{set_name}', which is not a {} capability",
                        level.as_str(),
                        expected.as_str()
                    ));
                }
                if !set.members.iter().any(|member| member == name) {
                    return Err(format!(
                        "capability '{name}' is a member of '{set_name}', which does not list it"
                    ));
                }
                let one_more_segment = name
                    .strip_prefix(set_name)
                    .and_then(|rest| rest.strip_prefix('.'))
                    .is_some_and(|segment| !segment.is_empty() && !segment.contains('.'));
                if !one_more_segment {
                    return Err(format!(
                        "capability '{name}' is not the name of its set '{set_name}' with one more segment"
                    ));
                }
                if set.class != entry.class
                    || set.bundle != entry.bundle
                    || set.default_cancel_window_seconds != entry.default_cancel_window_seconds
                    || set.limit_fields != entry.limit_fields
                {
                    return Err(format!(
                        "capability '{name}' must take the class, bundle, default cancel window and limit fields of its set '{set_name}'"
                    ));
                }
            }
        }
        if level == CapabilityLevel::Tool && !entry.members.is_empty() {
            return Err(format!(
                "tool capability '{name}' has members; only a capability set has"
            ));
        }
        for member in &entry.members {
            let listed = self.entries.get(member).ok_or_else(|| {
                format!("capability set '{name}' lists '{member}', which is not registered")
            })?;
            if listed.member_of.as_deref() != Some(name.as_str()) {
                return Err(format!(
                    "capability set '{name}' lists '{member}', which is a member of '{}'",
                    listed.member_of.as_deref().unwrap_or("no set")
                ));
            }
        }
        Ok(())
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

    /// The operations' capabilities of the capability set `set`
    /// (§ "Capability sets", "Admitted members"): its tool capabilities, and
    /// the connector capabilities of its webhook dispatches (a connector
    /// capability with a trigger operation). Empty for a name that is not a
    /// set of this registry.
    pub fn set_operations(&self, set: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        if let Some(entry) = self.entries.get(set).filter(|entry| entry.is_set()) {
            self.collect_operations(entry, &mut out);
        }
        out
    }

    /// The operations' capabilities of the direct member `member` of a set:
    /// a connector capability's ([`Self::set_operations`]), or a tool
    /// capability itself. What excluding `member` takes out of `admitted`.
    fn member_operations(&self, member: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        if let Some(entry) = self.entries.get(member) {
            if entry.level == Some(CapabilityLevel::Tool) {
                out.insert(entry.name.clone());
            } else {
                self.collect_operations(entry, &mut out);
            }
        }
        out
    }

    /// Add the operations' capabilities of the set `entry` to `out`: for a
    /// connector capability its tool capabilities and, with a webhook
    /// dispatch (its trigger operation), itself; for a top-level capability
    /// those of each connector capability.
    fn collect_operations(&self, entry: &RegistryEntry, out: &mut BTreeSet<String>) {
        match entry.level {
            Some(CapabilityLevel::Connector) => {
                if entry.has_trigger_operation {
                    out.insert(entry.name.clone());
                }
                out.extend(entry.members.iter().cloned());
            }
            Some(CapabilityLevel::Top) => {
                for member in &entry.members {
                    if let Some(connector) = self.entries.get(member) {
                        self.collect_operations(connector, out);
                    }
                }
            }
            _ => {}
        }
    }

    /// The capability set of this registry an entry keyed `raw` is keyed by.
    fn set_keyed(&self, raw: &str) -> Option<&RegistryEntry> {
        match PolicyKey::parse(raw) {
            Ok(PolicyKey::Capability(name)) => self.entries.get(&name).filter(|e| e.is_set()),
            _ => None,
        }
    }

    /// What an entry of the set `set` admits when a person has not chosen:
    /// the set's operations' capabilities less those of the members `entry`
    /// excludes, sorted.
    fn default_admitted(&self, set: &RegistryEntry, entry: &PolicyEntry) -> Vec<String> {
        let mut operations = self.set_operations(&set.name);
        for excluded in entry.exclude.iter().flatten() {
            for operation in self.member_operations(excluded) {
                operations.remove(&operation);
            }
        }
        operations.into_iter().collect()
    }

    /// Whether `name`, which this registry does not hold, is spelled as a
    /// connector or tool capability of a registered top-level capability: the
    /// top-level name followed by one or two segments of lowercase ASCII
    /// letters, digits and `_` (§ "Capability sets", the naming rule). Such a
    /// name is a capability of a connector that is not installed.
    pub fn names_uninstalled_member(&self, name: &str) -> bool {
        if self.entries.contains_key(name) {
            return false;
        }
        self.entries
            .values()
            .filter(|entry| entry.level == Some(CapabilityLevel::Top))
            .any(|top| {
                name.strip_prefix(top.name.as_str())
                    .and_then(|rest| rest.strip_prefix('.'))
                    .is_some_and(|rest| {
                        let segments: Vec<&str> = rest.split('.').collect();
                        (1..=2).contains(&segments.len())
                            && segments.iter().all(|segment| {
                                !segment.is_empty()
                                    && segment.bytes().all(|b| {
                                        b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'
                                    })
                            })
                    })
            })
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

    /// Whether the key matches operation `op` of capability `entry`. A
    /// capability key matches the capability and, when it is a capability
    /// set, every member of it (APR-AREQ7's key table), as an organization
    /// cap, a cap's bounds and its minimum cancel window apply them. The
    /// workspace resolution does not use this for a set's key: a set's entry
    /// applies to a member only as § "How a set's entry applies" walks it.
    pub fn matches(&self, entry: &RegistryEntry, op: Operation<'_>) -> bool {
        match self {
            PolicyKey::Capability(name) => {
                *name == entry.name
                    || entry.containing_sets().iter().any(|(set, _)| *set == name.as_str())
            }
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
    /// For an entry keyed by a capability set: the direct members it excludes
    /// (connector capabilities of a top-level capability, tool capabilities
    /// of a connector capability). Neither this entry nor an entry of a set
    /// above it applies to an excluded member
    /// (`specs/Department-SaaS-Connectors.md` § "Capability sets",
    /// "Excluding members").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude: Option<Vec<String>>,
    /// For an entry keyed by a capability set: the operations' capabilities
    /// of the set a person has accepted for the entry. The entry's effect
    /// decides alone only for these; for any other member it can only make
    /// the effect stricter (§ "Capability sets", "Admitted members", "How a
    /// set's entry applies" step 3). Absent admits nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admitted: Option<Vec<String>>,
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
    /// Not a field of a cap entry: the organization cap takes no exclusions
    /// and no admissions (§ "Capability sets", "Excluding members", "How
    /// this composes with the generic layer"). It is read only so that
    /// [`validate_cap`] can refuse a cap that names it, instead of serde
    /// dropping it unseen; it is never written and is not in the schema.
    #[serde(default, skip_serializing)]
    #[cfg_attr(feature = "utoipa", schema(ignore))]
    pub exclude: Option<serde_json::Value>,
    /// Not a field of a cap entry, as `exclude`.
    #[serde(default, skip_serializing)]
    #[cfg_attr(feature = "utoipa", schema(ignore))]
    pub admitted: Option<serde_json::Value>,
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

/// How [`match_rules`] treats a capability key naming a set that contains the
/// capability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SetKeys {
    /// Passed over: the workspace resolution walks the sets itself (§ "How a
    /// set's entry applies").
    Walked,
    /// Ranked with the key of the capability itself, the strictest winning:
    /// an organization cap entry keyed by a set caps every member, whatever
    /// a member's own cap entry says (§ "How this composes with the generic
    /// layer", "The organization cap").
    Strictest,
}

/// Rules 1 to 3 of the precedence over `entries`: the effect the entries give
/// operation `op` of `entry` in `context`, and the key that gave it.
fn match_rules<'k, S>(
    entries: impl Iterator<Item = (&'k PolicyKey, S)>,
    entry: &RegistryEntry,
    op: Operation<'_>,
    context: PolicyContext,
    sets: SetKeys,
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
            PolicyKey::Capability(name) => {
                if *name != entry.name && sets == SetKeys::Walked {
                    continue;
                }
                if exact.is_none_or(|(held, _)| effect > held) {
                    exact = Some((effect, key));
                }
            }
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

/// The parsed admin entries of a workspace policy.
type AdminEntries<'a> = [(PolicyKey, &'a str, &'a PolicyEntry)];

/// The admin's entry keyed by the capability `name`, with its key as written.
fn keyed<'a>(admin: &AdminEntries<'a>, name: &str) -> Option<(&'a str, &'a PolicyEntry)> {
    admin
        .iter()
        .find(|(key, _, _)| matches!(key, PolicyKey::Capability(own) if own == name))
        .map(|(_, raw, value)| (*raw, *value))
}

/// The resolution an admin's entry keyed `raw` gives.
fn decided_by(raw: &str, effect: Effect) -> Resolution {
    Resolution {
        effect,
        source: EffectSource::Entry {
            key: raw.to_string(),
        },
        entry_key: Some(raw.to_string()),
    }
}

/// The workspace effect of `op` in `context`, before any cap: rule 1 over
/// the capability and the sets that contain it (§ "How a set's entry
/// applies", steps 1 to 3), then rules 2 to 5 and the refinement rule
/// (step 4).
fn workspace_effect(
    registry: &CapabilityRegistry,
    policy: PolicyRef<'_>,
    entry: &RegistryEntry,
    op: Operation<'_>,
    context: PolicyContext,
    depth: usize,
) -> Resolution {
    let admin = parsed(policy.effects);
    // Step 1: the entry keyed by the capability itself, if it sets X.
    if let Some((raw, value)) = keyed(&admin, &entry.name) {
        if let Some(effect) = value.setting.in_context(context) {
            return decided_by(raw, effect);
        }
    }
    let walk = SetWalk {
        registry,
        policy,
        admin: &admin,
        entry,
        op,
        context,
        depth,
    };
    walk.from(&entry.containing_sets())
}

/// One resolution's walk through the sets that contain its capability.
struct SetWalk<'w, 'p> {
    registry: &'w CapabilityRegistry,
    policy: PolicyRef<'p>,
    admin: &'w AdminEntries<'p>,
    entry: &'w RegistryEntry,
    op: Operation<'w>,
    context: PolicyContext,
    depth: usize,
}

impl SetWalk<'_, '_> {
    /// Steps 2 and 3 over `chain` (the containing sets, innermost first,
    /// each with the member the capability belongs through), falling to
    /// step 4 when they find nothing:
    ///
    /// - an entry that excludes that member stops the walk: neither it nor
    ///   an entry of a set above applies, so step 4 decides;
    /// - an entry that does not set the context is passed over;
    /// - the first entry that sets it decides, when its `admitted` holds the
    ///   capability; otherwise the capability takes the stricter of that
    ///   entry's effect and what it would have without it (the walk
    ///   continued above it, then step 4), as [`Self::stricter`] decides.
    fn from(&self, chain: &[(&str, &str)]) -> Resolution {
        for (index, (set, via)) in chain.iter().enumerate() {
            let Some((raw, value)) = keyed(self.admin, set) else {
                continue;
            };
            if value.exclude.iter().flatten().any(|member| member.as_str() == *via) {
                break;
            }
            let Some(effect) = value.setting.in_context(self.context) else {
                continue;
            };
            let found = decided_by(raw, effect);
            if value.admitted.iter().flatten().any(|member| *member == self.entry.name) {
                return found;
            }
            let without = self.from(&chain[index + 1..]);
            return self.stricter(found, without);
        }
        self.outside_sets()
    }

    /// Step 3's "stricter of" `found`, an entry whose `admitted` lacks the
    /// capability, and `without`, what the capability has without it. That
    /// entry "does not decide alone", so it never governs the step on its
    /// own terms when `without` is at least as strict.
    ///
    /// - The stricter effect wins.
    /// - On equal effects other than `unattended`, no limits or cancel
    ///   window apply, so the result names `without` when an entry decided
    ///   it, and `found` otherwise (a preset, `approval` or a refinement).
    /// - On `unattended` against `unattended`, what the step may do is
    ///   bounded by the deciding entry's limits (APR-AREQ9 item 5) and
    ///   delayed by its cancel window, and the spec does not say which entry
    ///   is stricter. One is at least as strict as the other when its limits
    ///   are within the other's ([`CapabilityLimits::within`]; an entry
    ///   with no limits, or a preset, bounds nothing) and its cancel window
    ///   is at least as long. The strictly stricter one decides; when both
    ///   are as strict as each other, `without` does, unless it came from no
    ///   entry. When neither is (say lower per-step cap on one, lower period
    ///   cap or shorter cancel window on the other), naming either would let
    ///   the step past a bound the other sets, and no single entry holds
    ///   both: the step is `approval`, so a person decides it. This is the
    ///   safer reading of a case the spec leaves open.
    fn stricter(&self, found: Resolution, without: Resolution) -> Resolution {
        if without.effect != found.effect {
            return if without.effect > found.effect {
                without
            } else {
                found
            };
        }
        let effects = self.policy.effects;
        let prefer_without = without.entry_key.is_some();
        if found.effect != Effect::Unattended {
            return if prefer_without { without } else { found };
        }
        let unbounded = CapabilityLimits::default();
        let limits = |entry: Option<&PolicyEntry>| {
            entry
                .and_then(|entry| entry.limits.clone())
                .unwrap_or_else(|| unbounded.clone())
        };
        let window = |entry: Option<&PolicyEntry>| {
            entry
                .and_then(|entry| entry.cancel_window_seconds)
                .unwrap_or(self.entry.default_cancel_window_seconds)
        };
        let found_entry = found.entry_key.as_deref().and_then(|key| effects.get(key));
        let without_entry = without.entry_key.as_deref().and_then(|key| effects.get(key));
        let at_least_as_strict = |a: Option<&PolicyEntry>, b: Option<&PolicyEntry>| {
            limits(a).within(&limits(b)).is_ok() && window(a) >= window(b)
        };
        match (
            at_least_as_strict(without_entry, found_entry),
            at_least_as_strict(found_entry, without_entry),
        ) {
            (true, true) if !prefer_without => found,
            (true, _) => without,
            (false, true) => found,
            (false, false) => Resolution {
                effect: Effect::Approval,
                source: found.source,
                entry_key: None,
            },
        }
    }

    /// Step 4: APR-AREQ7's rules 2 to 5, and, when the capability refines
    /// another, the refinement rule: the stricter of those and the effect of
    /// the same operation under the capability it refines.
    fn outside_sets(&self) -> Resolution {
        let SetWalk {
            registry,
            policy,
            admin,
            entry,
            op,
            context,
            depth,
        } = *self;
        let own = match match_rules(
            admin.iter().map(|(key, _, value)| (key, move |c| value.setting.in_context(c))),
            entry,
            op,
            context,
            SetKeys::Walked,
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
                    SetKeys::Walked,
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
        // A refinement is never looser than what it refines. Step 1 has
        // returned already when the admin wrote an entry for the refinement
        // itself, and steps 2 and 3 when a set's entry decided it.
        let Some(parent) = entry.refines.as_deref().and_then(|name| registry.get(name)) else {
            return own;
        };
        if depth > 16 {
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
        SetKeys::Strictest,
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
    Ok(resolve_entry(registry, policy, caps, entry, op, context))
}

/// [`resolve_effect`] for the capability `entry`, which need not be one of
/// `registry`'s (a set's joining member is not).
fn resolve_entry(
    registry: &CapabilityRegistry,
    policy: PolicyRef<'_>,
    caps: &[CapRef<'_>],
    entry: &RegistryEntry,
    op: Operation<'_>,
    context: PolicyContext,
) -> Resolution {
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
    resolution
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

/// Every operation of `registry` resolved under `policy` and `caps`: the
/// operations each capability has of its own
/// ([`RegistryEntry::own_operations`]), so a top-level capability gets no row
/// and a connector capability only the row of its webhook dispatch.
pub fn effective_effects(
    registry: &CapabilityRegistry,
    policy: PolicyRef<'_>,
    caps: &[CapRef<'_>],
) -> Vec<OperationEffect> {
    let mut out = Vec::new();
    for entry in registry.entries() {
        for (op, contexts) in entry.own_operations() {
            let resolve = |context| {
                let resolution = resolve_entry(registry, policy, caps, entry, op, context);
                ContextEffect {
                    effect: resolution.effect,
                    source: resolution.source,
                }
            };
            // The row always carries the `session` effect, which the type
            // requires; a webhook dispatch, whose only context is `trigger`,
            // carries it too, as the effect its operation would have there.
            let session = resolve(PolicyContext::Session);
            let trigger = contexts
                .contains(&PolicyContext::Trigger)
                .then(|| resolve(PolicyContext::Trigger));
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
    /// With `?workspace=`, for a capability set whose workspace entry
    /// excludes members: those members (`specs/Department-SaaS-Connectors.md`
    /// § "Connector records and surfaces": "a set's entry gives its
    /// `exclude`").
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
    /// With `?workspace=`, for a capability set with a workspace entry: the
    /// operations' capabilities of the set the entry neither admits nor
    /// excludes ([`not_admitted`]), which its effect can only make stricter.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_admitted: Vec<String>,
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
/// capability and the key. The spend rule covers every operation a call
/// carries ([`RegistryEntry::own_operations`]: none of a top-level
/// capability's own, only the webhook dispatch of a connector capability)
/// and the member that may join each spend set, which no entry admits.
///
/// An entry keyed by a capability set may also carry `exclude`, naming direct
/// members of the set, and `admitted`, naming the set's operations'
/// capabilities ([`CapabilityRegistry::set_operations`]); no other entry
/// takes either. An entry that only excludes sets no effect and is accepted.
/// An `admitted` may name an excluded member's capability: the exclusion
/// decides it, and refusing it would make excluding a member that the fill
/// had admitted a two-field write.
pub fn validate_policy(
    registry: &CapabilityRegistry,
    policy: PolicyRef<'_>,
    caps: &[CapRef<'_>],
) -> Result<(), String> {
    validate_policy_write(registry, &PolicyEffects::new(), policy, caps)
}

/// Check the `exclude` and `admitted` of the entry keyed `raw` (see
/// [`validate_policy`]); a name that `previous`, the entry before the
/// write, already held in the same list is kept unchecked.
fn check_set_fields(
    registry: &CapabilityRegistry,
    raw: &str,
    value: &PolicyEntry,
    previous: Option<&PolicyEntry>,
) -> Result<(), String> {
    if value.exclude.is_none() && value.admitted.is_none() {
        return Ok(());
    }
    let Some(set) = registry.set_keyed(raw) else {
        let field = if value.exclude.is_some() {
            "exclude"
        } else {
            "admitted"
        };
        return Err(format!(
            "entry '{raw}' takes no {field}: only an entry keyed by a capability set (a top-level or connector capability) does"
        ));
    };
    let held = |list: Option<&Vec<String>>, name: &str| {
        list.is_some_and(|list| list.iter().any(|held| held == name))
    };
    for member in value.exclude.iter().flatten() {
        if !set.members.contains(member) && !held(previous.and_then(|p| p.exclude.as_ref()), member)
        {
            return Err(format!(
                "entry '{raw}' excludes '{member}', which is not a direct member of the capability set '{}'",
                set.name
            ));
        }
    }
    if let Some(admitted) = &value.admitted {
        let operations = registry.set_operations(&set.name);
        for member in admitted {
            if !operations.contains(member)
                && !held(previous.and_then(|p| p.admitted.as_ref()), member)
            {
                return Err(format!(
                    "entry '{raw}' admits '{member}', which is not one of the operations' capabilities of the capability set '{}'",
                    set.name
                ));
            }
        }
    }
    Ok(())
}

/// The spend rule of APR-AREQ9 and the entry checks, for [`validate_policy`]
/// and [`validate_policy_write`].
fn validate_entries(
    registry: &CapabilityRegistry,
    before: &PolicyEffects,
    policy: PolicyRef<'_>,
    caps: &[CapRef<'_>],
) -> Result<(), String> {
    for (raw, value) in policy.effects {
        let key = PolicyKey::parse(raw)?;
        let previous = before.get(raw);
        if let Err(why) = key.check(registry) {
            // An entry stored before the write, for a capability the
            // registry no longer holds, is kept and matches nothing; the
            // write may keep, change or delete it, but not create it.
            let Some(previous) = previous else {
                return Err(why);
            };
            check_kept_entry(raw, value, previous)?;
            continue;
        }
        let excludes = value.exclude.as_ref().is_some_and(|exclude| !exclude.is_empty());
        if !value.setting.sets_any() && !excludes {
            return Err(format!("entry '{raw}' sets no effect"));
        }
        check_set_fields(registry, raw, value, previous)?;
        if let Some(limits) = &value.limits {
            check_limits_apply(registry, &key, raw, limits)?;
        }
    }
    // The spend rule, over every operation a call carries
    // ([`RegistryEntry::own_operations`]), and over the member that may join
    // each spend set: installing a connector needs no `org.change` and
    // re-validates no policy, so a new member, which no set's entry
    // admits, must not resolve to an uncapped `unattended` through a
    // shorthand, `*` or the preset either.
    for entry in registry.entries().filter(|entry| entry.class == CapabilityClass::Spend) {
        for (op, contexts) in entry.own_operations() {
            for context in contexts {
                let resolution = resolve_entry(registry, policy, caps, entry, op, context);
                check_spend_capped(policy, &resolution, context, || {
                    format!("capability '{}'", entry.name)
                })?;
            }
        }
        let Some(joining) = entry.joining_member() else {
            continue;
        };
        // Its calls, not its own operations: a connector that joins a
        // top-level capability has no entry, so its tools resolve through
        // the same sets as it does, and that is what is checked here.
        for op in joining.operations() {
            for context in joining.contexts() {
                let resolution = resolve_entry(registry, policy, caps, &joining, op, context);
                check_spend_capped(policy, &resolution, context, || {
                    format!(
                        "a capability that joins the capability set '{}'",
                        entry.name
                    )
                })?;
            }
        }
    }
    Ok(())
}

/// The spend rule of APR-AREQ9 for one resolved operation of a capability
/// of class `spend`: an `unattended` effect needs a per-step cap and a period
/// cap in a named currency on the entry that decided it. `what` names the
/// capability in the refusal.
fn check_spend_capped(
    policy: PolicyRef<'_>,
    resolution: &Resolution,
    context: PolicyContext,
    what: impl FnOnce() -> String,
) -> Result<(), String> {
    if resolution.effect != Effect::Unattended {
        return Ok(());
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
    if capped {
        return Ok(());
    }
    let key = match (&decided, &resolution.source) {
        (Some((key, _)), _) => (*key).to_string(),
        (None, EffectSource::Preset { preset, key }) => {
            format!("{key} of preset {}", preset.as_str())
        }
        (None, source) => source.to_string(),
    };
    Err(format!(
        "{} (class spend) would be unattended in the {} context through '{key}' without a per-step cap and a period cap in a named currency on that entry",
        what(),
        context.as_str()
    ))
}

/// Check a write to the entry keyed `raw`, which `previous` held before the
/// write and whose capability the registry no longer holds (its connector
/// is not installed): it still sets an effect or excludes, every name of its
/// `exclude` and `admitted` was in the same list before (the set is gone, so
/// no new name can be checked; § "Excluding members": a name the set does
/// not have is refused), and its limits are well formed. Which limit
/// fields apply cannot be checked without the capability; the entry matches
/// nothing until its connector returns, when a write is checked in full.
fn check_kept_entry(raw: &str, value: &PolicyEntry, previous: &PolicyEntry) -> Result<(), String> {
    let excludes = value.exclude.as_ref().is_some_and(|exclude| !exclude.is_empty());
    if !value.setting.sets_any() && !excludes {
        return Err(format!("entry '{raw}' sets no effect"));
    }
    for (field, now, was) in [
        ("exclude", &value.exclude, &previous.exclude),
        ("admitted", &value.admitted, &previous.admitted),
    ] {
        for name in now.iter().flatten() {
            if !was.iter().flatten().any(|held| held == name) {
                return Err(format!(
                    "entry '{raw}' names '{name}' in {field} anew, but its capability is not installed, so the name cannot be checked"
                ));
            }
        }
    }
    if let Some(limits) = &value.limits {
        check_limits_well_formed(raw, limits)?;
    }
    Ok(())
}

/// Check a workspace policy write: `after` is the policy the write would
/// store and `before` the entries stored before it. It checks what
/// [`validate_policy`] checks, except what `before` already held
/// (§ "Capability sets", "When the store changes"): an entry keyed by a
/// connector or tool capability whose connector is no longer installed is
/// kept and matches nothing, and the write may keep, change or delete it
/// (only creating one is refused); the names of an `exclude` or `admitted`
/// list that were in that entry's list before are kept likewise. Call it on
/// `after` as [`fill_admitted_on_create`] left it.
pub fn validate_policy_write(
    registry: &CapabilityRegistry,
    before: &PolicyEffects,
    after: PolicyRef<'_>,
    caps: &[CapRef<'_>],
) -> Result<(), String> {
    validate_entries(registry, before, after, caps)
}

/// Settle `admitted` of every entry of a workspace policy write
/// (§ "Capability sets", "Admitted members"; APR-AREQ11: a field the write
/// leaves out keeps its value). `after` is the policy the write would store,
/// `before` the entries stored before it, and `named_admitted` the keys
/// whose entry the write names `admitted` for, `null` included
/// ([`admitted_named_by`] reads them from the request). For each entry of
/// `after` keyed by a capability set of `registry`:
///
/// - the write names `admitted`: a list is kept as named, and `null` (a
///   merge patch deleting it, or a body naming it `null`) admits nothing,
///   stored as an empty list;
/// - the write does not name it and the entry was in `before`: it keeps
///   `before`'s value, whatever the request body held;
/// - the write creates the entry without naming it: it gets the set's
///   operations' capabilities less those it excludes.
///
/// So after the upgrade fill ([`fill_admitted_upgrade`]) has run, no write
/// leaves an entry keyed by an installed set without `admitted`, and no
/// later fill can mistake an entry an administrator wrote for one written
/// before `admitted` existed. Entries keyed by anything else are untouched.
/// Returns, by key, what the creation fill admitted, for the audit record.
/// Deterministic; call it before [`validate_policy_write`].
pub fn fill_admitted_on_create(
    registry: &CapabilityRegistry,
    before: &PolicyEffects,
    after: &mut PolicyEffects,
    named_admitted: &BTreeSet<String>,
) -> BTreeMap<String, Vec<String>> {
    let mut filled = BTreeMap::new();
    for (raw, entry) in after.iter_mut() {
        let Some(set) = registry.set_keyed(raw) else {
            continue;
        };
        if named_admitted.contains(raw) {
            entry.admitted.get_or_insert_with(Vec::new);
        } else if let Some(previous) = before.get(raw) {
            entry.admitted.clone_from(&previous.admitted);
        } else {
            let admitted = registry.default_admitted(set, entry);
            entry.admitted = Some(admitted.clone());
            filled.insert(raw.clone(), admitted);
        }
    }
    filled
}

/// The keys whose entry a workspace policy write names `admitted` for, from
/// the request's `effects` object: a `PUT` body's or a merge patch's
/// (RFC 7396). An entry object with an `admitted` member names it, `null`
/// included; a key whose value is not an object (a merge patch's `null`
/// removing the entry) names nothing. Empty when `effects` is not an object.
pub fn admitted_named_by(effects: &serde_json::Value) -> BTreeSet<String> {
    effects
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, entry)| entry.as_object().is_some_and(|entry| entry.contains_key("admitted")))
        .map(|(key, _)| key.clone())
        .collect()
}

/// The one-time fill of the entries written before `admitted` existed
/// (§ "Capability sets", "Entries written before `admitted` existed"), for
/// one stored workspace policy. `upgraded` is the policy's persisted marker
/// that this fill has run for it; when it is set nothing changes and the
/// answer is `None`. Otherwise every entry of `effects` keyed by a
/// capability set of `registry` that has no `admitted` gets the set's
/// operations' capabilities less those it excludes, and the answer is what
/// it admitted, by key (empty when no entry needed it). The caller then
/// stores the marker with the policy, in the same transaction as the new
/// revision when the answer is not empty (the upgrade's audited change,
/// with no person), and alone when it is.
///
/// The marker is what makes it run once: an entry without `admitted` that a
/// later write left so is not one written before `admitted` existed.
/// [`fill_admitted_on_create`] leaves no such entry on an installed set,
/// but an entry kept for a connector that is not installed during the
/// upgrade, or a policy restored from before it, could still hold one.
/// Deterministic.
pub fn fill_admitted_upgrade(
    registry: &CapabilityRegistry,
    effects: &mut PolicyEffects,
    upgraded: bool,
) -> Option<BTreeMap<String, Vec<String>>> {
    if upgraded {
        return None;
    }
    let mut filled = BTreeMap::new();
    for (raw, entry) in effects.iter_mut() {
        if entry.admitted.is_some() {
            continue;
        }
        if let Some(set) = registry.set_keyed(raw) {
            let admitted = registry.default_admitted(set, entry);
            entry.admitted = Some(admitted.clone());
            filled.insert(raw.clone(), admitted);
        }
    }
    Some(filled)
}

/// The operations' capabilities of the set `key` that `entry` does not
/// admit and does not exclude, which `GET /api/v1/capabilities?workspace=`
/// and the WebUI show on the set's row. Empty when `key` is not a set.
pub fn not_admitted(registry: &CapabilityRegistry, key: &str, entry: &PolicyEntry) -> Vec<String> {
    let Some(set) = registry.set_keyed(key) else {
        return Vec::new();
    };
    let admitted: BTreeSet<&String> = entry.admitted.iter().flatten().collect();
    registry
        .default_admitted(set, entry)
        .into_iter()
        .filter(|operation| !admitted.contains(operation))
        .collect()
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
    check_limits_well_formed(raw, limits)
}

/// Check that `limits` of the entry keyed `raw` are well formed: amounts
/// name their currency, and a period cap has a period.
fn check_limits_well_formed(raw: &str, limits: &CapabilityLimits) -> Result<(), String> {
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
        if let Err(why) = key.check(registry) {
            // A connector or tool capability whose connector is not installed
            // is kept and matches nothing, so removing one connector does not
            // void the cap of every other (§ "Capability sets", "When the
            // store changes"); any other unknown key fails the cap closed.
            let kept = matches!(&key, PolicyKey::Capability(name) if registry.names_uninstalled_member(name));
            if !kept {
                return Err(why);
            }
        }
        for (field, named) in [("exclude", &value.exclude), ("admitted", &value.admitted)] {
            if named.is_some() {
                return Err(format!(
                    "cap entry '{raw}' takes no {field}: the organization cap caps every member of a set, with no exclusion and no admission"
                ));
            }
        }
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
#[path = "capability_policy_set_tests.rs"]
mod set_tests;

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
            level: None,
            member_of: None,
            members: Vec::new(),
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
            ..PolicyEntry::default()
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
                    ..PolicyEntry::default()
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
