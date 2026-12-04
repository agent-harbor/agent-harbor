// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The effective `[agent-config]` of a task: the section merged over every
//! configuration layer by the rules `specs/Shared-Agent-Configuration/` states,
//! with the security-critical values a repository or workspace layer
//! introduces held back until the user consents to them.
//!
//! # Why the section is not read from the merged document
//!
//! `config-core` merges layers key by key: tables deep-merge and arrays are
//! replaced whole. Four of this section's rules are not that merge:
//!
//! - a named item (`commands.<name>`, …) is replaced **whole** by a higher
//!   layer's definition, because consent binds a complete entry and a command
//!   assembled from two layers' fields is one no layer wrote (the rule
//!   `[[branch.ensure-privileged-session-prerequisites]]` follows, for the same
//!   reason);
//! - `hooks`, `permissions.ask`/`deny`/`allow`, `context.ignore` and
//!   `instructions` **accumulate** over layers;
//! - permissions are **monotonic**: a repository or workspace layer may add
//!   `deny` and `ask` rules and pick a stricter `approval-mode` freely, while
//!   its `allow` rules and a looser mode need consent;
//! - hooks, `allow` rules, a looser mode, `env`, an MCP server's `command`/`url`
//!   and a command template using `!{…}` from such a layer need **consent**
//!   (README § Security), recorded in the store `branch.post-create` uses.
//!
//! So [`resolve_agent_config`] reads every layer (the same
//! [`ConfigLayerView`]s the sandbox profile catalog merges), and is the one
//! reader of the section.
//!
//! # Consent
//!
//! The resolver does not prompt or open a database. It asks a
//! [`ConsentLookup`] whether a [`ConsentQuery`] was consented; `ah-cli`
//! answers from `ah_local_db::HookConsentStore`, keyed by the query's `key`,
//! the SHA-256 of its `text` and its `scope` — the record shape
//! `branch.post-create` hooks use, so a changed value is a new question. A
//! caller runs the resolution once with [`NoConsent`], looks up every
//! [`AgentConfigResolution::consent_candidates`] entry, and resolves again
//! with the answers.

use std::collections::{BTreeMap, HashSet};
use std::fmt;

use super::schema::{
    AgentConfigSection, ApprovalMode, CommandEntry, CommitAttribution, Effort, HookEntry,
    McpServerEntry, RuleEntry, SkillEntry, SubagentEntry, UiTheme,
};
use super::validate::{analyse_template, section_faults};
use super::{AGENT_CONFIG_SECTION, NamedEntry};
use crate::policy_floor::{
    ConfigScopeTier, FloorRefusalKind, KeyRequest, ScopeRef, SecurityCriticalKey, SecurityValue,
    SessionPolicy, apply_policy_floor,
};
use crate::sandbox_profiles::ConfigLayerView;
use crate::session_trust::ThirdPartyGrantPresence;

/// The layer tags `agent-config.ui.*` is read from: the user's own file, the
/// account's managed file, and the invoking user's environment, `--config`
/// and flags (`Session-Settings.md` § Terminal presentation: "User scope
/// only").
pub const USER_LAYER_TAGS: &[&str] = &[
    "user",
    "managed",
    "environment",
    "cli-config",
    "command-line",
];

/// One configuration layer, as a resolution reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerRef {
    /// The scope tag and the tier the layer was loaded at.
    pub scope: ScopeRef,
    /// The file or database fragment, when known.
    pub origin: Option<String>,
}

impl LayerRef {
    fn of(view: &ConfigLayerView) -> Self {
        Self {
            scope: view.scope.clone(),
            origin: view.origin.clone(),
        }
    }

    /// Whether the layer is a repository or workspace layer whose
    /// security-critical values need consent.
    pub fn is_untrusted(&self) -> bool {
        self.scope.tier == ConfigScopeTier::Untrusted
    }
}

impl fmt::Display for LayerRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.origin {
            Some(origin) => write!(f, "{} layer ({origin})", self.scope.tag),
            None => write!(f, "{} layer", self.scope.tag),
        }
    }
}

/// A value and the layer it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sourced<T> {
    /// The value.
    pub value: T,
    /// The layer that set it.
    pub layer: LayerRef,
}

/// One consent question: may the value `text` of `key`, introduced by the
/// layer of scope `scope`, be used?
///
/// The fields are the `(hook_key, command_text, introducing_scope)` triple of
/// `ah_local_db::HookConsentStore`, which stores the SHA-256 of `text`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ConsentQuery {
    /// The dotted key of the value (`agent-config.hooks.<id>`,
    /// `agent-config.permissions.allow`, `agent-config.env.<NAME>`, …).
    pub key: String,
    /// The value's canonical text; a changed value is a new question.
    pub text: String,
    /// The introducing scope's tag (`repo`, `repo-user`, `workspace-file`).
    pub scope: String,
}

/// Answers consent questions (see [`ConsentQuery`]).
pub trait ConsentLookup {
    /// Whether the user consented to exactly this value from this scope.
    fn is_consented(&self, query: &ConsentQuery) -> bool;
}

/// Nothing is consented.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoConsent;

impl ConsentLookup for NoConsent {
    fn is_consented(&self, _query: &ConsentQuery) -> bool {
        false
    }
}

impl ConsentLookup for HashSet<ConsentQuery> {
    fn is_consented(&self, query: &ConsentQuery) -> bool {
        self.contains(query)
    }
}

/// What became of one security-critical value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecurityState {
    /// From a trusted layer (system, org, team, user, the invoking user's own
    /// input): in effect.
    Trusted,
    /// From a repository or workspace layer, and it only narrows (a `deny` or
    /// `ask` rule, a stricter mode): in effect without consent.
    Narrowing,
    /// From a repository or workspace layer, consented for exactly this text:
    /// in effect.
    Consented,
    /// From a repository or workspace layer, not consented: withheld.
    NeedsConsent,
    /// Refused under a third-party grant; consent cannot admit it.
    RefusedByGrant {
        /// The refusal's stable id.
        id: &'static str,
    },
}

impl SecurityState {
    /// Whether the value is in effect.
    pub fn applies(&self) -> bool {
        matches!(self, Self::Trusted | Self::Narrowing | Self::Consented)
    }

    /// A one-line description for the reports.
    pub fn describe(&self) -> String {
        match self {
            Self::Trusted => "trusted scope — applies without consent".to_string(),
            Self::Narrowing => {
                "repository or workspace scope, narrowing — applies without consent".to_string()
            }
            Self::Consented => "consent: GRANTED (persisted for this value) — applies".to_string(),
            Self::NeedsConsent => {
                "consent: NOT GRANTED — withheld (fail-closed) until consented".to_string()
            }
            Self::RefusedByGrant { id } => format!(
                "REFUSED ({id}): a third-party BYOS grant's policy floor does not admit this \
                 value, and consent cannot"
            ),
        }
    }
}

/// One security-critical value a layer set, and what became of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecurityCriticalValue {
    /// Its class in the closed security-critical key set.
    pub key: SecurityCriticalKey,
    /// The value's own dotted key (`agent-config.hooks.fmt`, …).
    pub item: String,
    /// The layer that set it.
    pub layer: LayerRef,
    /// The consent question it is (asked only for an untrusted layer).
    pub consent: ConsentQuery,
    /// What became of it.
    pub state: SecurityState,
}

/// A named item in effect.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedItem<T> {
    /// The item's name (a hook's `id`).
    pub name: String,
    /// The definition in effect.
    pub entry: T,
    /// The layer whose definition is in effect.
    pub defined_by: LayerRef,
    /// Lower layers whose definitions it replaced, lowest first.
    pub replaced: Vec<LayerRef>,
    /// A higher layer whose `enabled = true` toggle re-enabled it.
    pub toggled_by: Option<LayerRef>,
}

/// A named item an `enabled = false` removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemovedItem {
    /// Its dotted key.
    pub key: String,
    /// The layer whose `enabled = false` removed it.
    pub removed_by: LayerRef,
    /// The layer that defined it, if any did.
    pub defined_by: Option<LayerRef>,
}

/// A value the resolution did not use, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IgnoredValue {
    /// Its dotted key.
    pub key: String,
    /// The layer that set it.
    pub layer: LayerRef,
    /// Why it was not used.
    pub reason: String,
}

/// A layer whose `[agent-config]` section is invalid. Its section contributes
/// nothing, as a layer that fails schema validation contributes nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentConfigFault {
    /// The dotted key.
    pub key: String,
    /// The layer.
    pub layer: LayerRef,
    /// What is wrong, without quoting the value.
    pub problem: String,
}

impl fmt::Display for AgentConfigFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (in the {}): {}", self.key, self.layer, self.problem)
    }
}

/// One layer's contribution to `agent-config.instructions`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstructionPart {
    /// The layer, named in the comment that precedes its text at delivery.
    pub layer: LayerRef,
    /// Its `text`.
    pub text: Option<String>,
    /// Its `files`.
    pub files: Vec<String>,
}

/// The effective `agent-config.instructions`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedInstructions {
    /// Each contributing layer's text and files, system first and CLI last,
    /// after the last `inherit = false`.
    pub parts: Vec<InstructionPart>,
    /// `agents-md`, when a layer set it.
    pub agents_md: Option<Sourced<bool>>,
}

impl ResolvedInstructions {
    /// Whether every agent reads the workspace's `AGENTS.md` (default `true`).
    pub fn agents_md(&self) -> bool {
        self.agents_md.as_ref().is_none_or(|value| value.value)
    }
}

/// The effective `agent-config.permissions`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedPermissions {
    /// `allow` rules in effect: every trusted layer's, and the consented
    /// rules of repository and workspace layers.
    pub allow: Vec<Sourced<String>>,
    /// `ask` rules: the union over every layer.
    pub ask: Vec<Sourced<String>>,
    /// `deny` rules: the union over every layer.
    pub deny: Vec<Sourced<String>>,
    /// The approval mode, or `None` for the launcher's choice.
    pub approval_mode: Option<Sourced<ApprovalMode>>,
    /// `strict`, when a layer set it.
    pub strict: Option<Sourced<bool>>,
}

impl ResolvedPermissions {
    /// `strict` (default `false`).
    pub fn strict(&self) -> bool {
        self.strict.as_ref().is_some_and(|value| value.value)
    }
}

/// The effective `agent-config.context`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedContext {
    /// `ignore`: the union over every layer.
    pub ignore: Vec<Sourced<String>>,
    /// `respect-gitignore`, when a layer set it.
    pub respect_gitignore: Option<Sourced<bool>>,
}

/// The effective `agent-config.ui` (user layers only).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedUi {
    /// `theme`.
    pub theme: Option<Sourced<UiTheme>>,
    /// `notifications`.
    pub notifications: Option<Sourced<bool>>,
    /// `status-line`.
    pub status_line: Option<Sourced<Vec<String>>>,
}

/// The effective `agent-config.agents.<agent>`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedAgentSettings {
    /// `model`.
    pub model: Option<Sourced<String>>,
    /// `effort`.
    pub effort: Option<Sourced<Effort>>,
}

/// The effective `[agent-config]` of a task, with the provenance and the
/// security decisions behind it.
#[derive(Clone, Debug, Default)]
pub struct AgentConfigResolution {
    /// Commands in effect, by name.
    pub commands: BTreeMap<String, ResolvedItem<CommandEntry>>,
    /// Rules in effect, by name.
    pub rules: BTreeMap<String, ResolvedItem<RuleEntry>>,
    /// Skills in effect, by name.
    pub skills: BTreeMap<String, ResolvedItem<SkillEntry>>,
    /// MCP servers in effect, by name.
    pub mcp_servers: BTreeMap<String, ResolvedItem<McpServerEntry>>,
    /// Subagents in effect, by name.
    pub subagents: BTreeMap<String, ResolvedItem<SubagentEntry>>,
    /// Hooks in effect, in order (lowest layer first), named by `id`.
    pub hooks: Vec<ResolvedItem<HookEntry>>,
    /// Instructions.
    pub instructions: ResolvedInstructions,
    /// Permissions.
    pub permissions: ResolvedPermissions,
    /// `effort`.
    pub effort: Option<Sourced<Effort>>,
    /// `agents.<agent>`.
    pub agents: BTreeMap<String, ResolvedAgentSettings>,
    /// `model-tiers.<tier>.<agent>`, by tier then agent.
    pub model_tiers: BTreeMap<&'static str, BTreeMap<String, Sourced<String>>>,
    /// `env`, by variable (only the values in effect).
    pub env: BTreeMap<String, Sourced<String>>,
    /// `context`.
    pub context: ResolvedContext,
    /// `telemetry`.
    pub telemetry: Option<Sourced<bool>>,
    /// `auto-memory`.
    pub auto_memory: Option<Sourced<bool>>,
    /// `commit-attribution`.
    pub commit_attribution: Option<Sourced<CommitAttribution>>,
    /// `ui`.
    pub ui: ResolvedUi,
    /// Items an `enabled = false` removed.
    pub removed: Vec<RemovedItem>,
    /// Values not used, and why.
    pub ignored: Vec<IgnoredValue>,
    /// Problems of layers whose section was not used.
    pub faults: Vec<AgentConfigFault>,
    /// Every security-critical value any layer set, in layer order, and what
    /// became of it.
    pub security: Vec<SecurityCriticalValue>,
    /// Every consent question a repository or workspace layer's values pose,
    /// whatever their current answer: the queries a caller looks up before
    /// resolving with the answers.
    pub consent_candidates: Vec<ConsentQuery>,
}

impl AgentConfigResolution {
    /// The security-critical values not in effect.
    pub fn withheld(&self) -> impl Iterator<Item = &SecurityCriticalValue> {
        self.security.iter().filter(|value| !value.state.applies())
    }

    /// The consent questions whose answer would change the resolution.
    pub fn pending_consent(&self) -> impl Iterator<Item = &ConsentQuery> {
        self.security
            .iter()
            .filter(|value| value.state == SecurityState::NeedsConsent)
            .map(|value| &value.consent)
    }
}

/// The default `id` of a hook entry that sets none: `h-` and the FNV-1a hash
/// of the entry's canonical JSON (`Hooks.md` § Keys: "Default: a hash of the
/// entry"). Not a security boundary: consent hashes the entry itself.
pub fn default_hook_id(entry: &HookEntry) -> String {
    let canonical = HookEntry {
        id: None,
        enabled: None,
        ..entry.clone()
    };
    let text = serde_json::to_string(&canonical).unwrap_or_default();
    // FNV-1a, 64-bit (http://www.isthe.com/chongo/tech/comp/fnv/).
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("h-{hash:016x}")
}

/// Resolve the task's `[agent-config]` from its configuration layers, lowest
/// precedence first (`config_core::Resolved::sandbox_effective_config`'s
/// layers), under `session` (whether a third-party grant is in force) and the
/// consent answers `consent` gives.
pub fn resolve_agent_config(
    layers: &[ConfigLayerView],
    session: SessionPolicy,
    consent: &dyn ConsentLookup,
) -> AgentConfigResolution {
    let mut resolver = Resolver {
        session,
        consent,
        out: AgentConfigResolution::default(),
        commands: BTreeMap::new(),
        rules: BTreeMap::new(),
        skills: BTreeMap::new(),
        mcp_servers: BTreeMap::new(),
        subagents: BTreeMap::new(),
        hooks: Vec::new(),
    };
    for view in layers {
        let Some(section) = view.document.get(AGENT_CONFIG_SECTION) else {
            continue;
        };
        let layer = LayerRef::of(view);
        let section: AgentConfigSection = match serde_json::from_value(section.clone()) {
            Ok(section) => section,
            Err(_) => {
                // serde's message quotes the offending value; say only where.
                resolver.out.faults.push(AgentConfigFault {
                    key: AGENT_CONFIG_SECTION.to_string(),
                    layer,
                    problem: "the section does not match the configuration schema".to_string(),
                });
                continue;
            }
        };
        let faults = section_faults(&section);
        if !faults.is_empty() {
            resolver
                .out
                .faults
                .extend(faults.into_iter().map(|(key, problem)| AgentConfigFault {
                    key,
                    layer: layer.clone(),
                    problem,
                }));
            continue;
        }
        resolver.apply(&layer, section);
    }
    resolver.finish()
}

/// One named item's state while the layers are read.
struct Slot<T> {
    definition: Option<(T, LayerRef)>,
    replaced: Vec<LayerRef>,
    toggle: Option<(bool, LayerRef)>,
}

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Self {
            definition: None,
            replaced: Vec::new(),
            toggle: None,
        }
    }
}

impl<T: NamedEntry> Slot<T> {
    /// The definition so far, when the layers read so far leave it disabled
    /// (by a toggle `enabled = false`, or by its own `enabled = false`).
    fn disabled_definition(&self) -> Option<&T> {
        let (entry, _) = self.definition.as_ref()?;
        let enabled = self.toggle.as_ref().map_or(entry.is_enabled(), |(enabled, _)| *enabled);
        (!enabled).then_some(entry)
    }
}

/// What makes a definition security-critical: its key class, its own dotted
/// key and its consent text.
type Critical = (SecurityCriticalKey, String, String);

struct Resolver<'a> {
    session: SessionPolicy,
    consent: &'a dyn ConsentLookup,
    out: AgentConfigResolution,
    commands: BTreeMap<String, Slot<CommandEntry>>,
    rules: BTreeMap<String, Slot<RuleEntry>>,
    skills: BTreeMap<String, Slot<SkillEntry>>,
    mcp_servers: BTreeMap<String, Slot<McpServerEntry>>,
    subagents: BTreeMap<String, Slot<SubagentEntry>>,
    hooks: Vec<(String, Slot<HookEntry>)>,
}

/// The canonical JSON of an entry, its consent text.
fn canonical<T: serde::Serialize>(entry: &T) -> String {
    serde_json::to_string(entry).unwrap_or_default()
}

impl Resolver<'_> {
    fn apply(&mut self, layer: &LayerRef, section: AgentConfigSection) {
        for (name, entry) in section.commands {
            apply_named(self, Kind::Commands, name, entry, layer, command_critical);
        }
        for (name, entry) in section.rules {
            apply_named(self, Kind::Rules, name, entry, layer, never_critical);
        }
        for (name, entry) in section.skills {
            apply_named(self, Kind::Skills, name, entry, layer, never_critical);
        }
        for (name, entry) in section.mcp_servers {
            apply_named(self, Kind::McpServers, name, entry, layer, mcp_critical);
        }
        for (name, entry) in section.subagents {
            apply_named(self, Kind::Subagents, name, entry, layer, never_critical);
        }
        for entry in section.hooks {
            self.apply_hook(entry, layer);
        }
        self.apply_instructions(&section.instructions, layer);
        self.apply_permissions(&section.permissions, layer);
        if let Some(effort) = section.effort {
            self.out.effort = Some(Sourced {
                value: effort,
                layer: layer.clone(),
            });
        }
        for (agent, settings) in section.agents {
            let slot = self.out.agents.entry(agent).or_default();
            if let Some(model) = settings.model {
                slot.model = Some(Sourced {
                    value: model,
                    layer: layer.clone(),
                });
            }
            if let Some(effort) = settings.effort {
                slot.effort = Some(Sourced {
                    value: effort,
                    layer: layer.clone(),
                });
            }
        }
        for (tier, models) in [
            ("fast", section.model_tiers.fast),
            ("balanced", section.model_tiers.balanced),
            ("strongest", section.model_tiers.strongest),
        ] {
            for (agent, model) in models.into_iter().flatten() {
                self.out.model_tiers.entry(tier).or_default().insert(
                    agent,
                    Sourced {
                        value: model,
                        layer: layer.clone(),
                    },
                );
            }
        }
        for (name, value) in section.env {
            let item = format!("{AGENT_CONFIG_SECTION}.env.{name}");
            let text = format!("{name}={value}");
            if self.gate(SecurityCriticalKey::AgentConfigEnv, item, text, layer) {
                self.out.env.insert(
                    name,
                    Sourced {
                        value,
                        layer: layer.clone(),
                    },
                );
            }
        }
        for pattern in section.context.ignore.into_iter().flatten() {
            push_unique(&mut self.out.context.ignore, pattern, layer);
        }
        if let Some(value) = section.context.respect_gitignore {
            self.out.context.respect_gitignore = Some(Sourced {
                value,
                layer: layer.clone(),
            });
        }
        if let Some(value) = section.telemetry {
            self.out.telemetry = Some(Sourced {
                value,
                layer: layer.clone(),
            });
        }
        if let Some(value) = section.auto_memory {
            self.out.auto_memory = Some(Sourced {
                value,
                layer: layer.clone(),
            });
        }
        if let Some(value) = section.commit_attribution {
            self.out.commit_attribution = Some(Sourced {
                value,
                layer: layer.clone(),
            });
        }
        self.apply_ui(section.ui, layer);
    }

    /// Decide one security-critical value: record it, and say whether it is
    /// in effect.
    fn gate(
        &mut self,
        key: SecurityCriticalKey,
        item: String,
        text: String,
        layer: &LayerRef,
    ) -> bool {
        let consent = ConsentQuery {
            key: item.clone(),
            text,
            scope: layer.scope.tag.clone(),
        };
        let state = self.state_of(key, layer, &consent);
        self.record(key, item, layer, consent, state, true)
    }

    /// Record one security-critical value. `candidate`: whether the value
    /// is one a repository or workspace layer may need consent for, so a
    /// caller looks its consent up before resolving again.
    fn record(
        &mut self,
        key: SecurityCriticalKey,
        item: String,
        layer: &LayerRef,
        consent: ConsentQuery,
        state: SecurityState,
        candidate: bool,
    ) -> bool {
        if candidate && layer.is_untrusted() && !self.out.consent_candidates.contains(&consent) {
            self.out.consent_candidates.push(consent.clone());
        }
        let applies = state.applies();
        self.out.security.push(SecurityCriticalValue {
            key,
            item,
            layer: layer.clone(),
            consent,
            state,
        });
        applies
    }

    /// The state of a value that widens what the agent may do: trusted from a
    /// trusted layer, consent-gated from an untrusted one, and refused under a
    /// third-party grant when the grant's floor refuses its scope
    /// (`policy_floor::GrantFloor::ConfiguredScopesOnly`: an untrusted layer or
    /// the invoking user's own input) or the layer is untrusted.
    fn state_of(
        &self,
        key: SecurityCriticalKey,
        layer: &LayerRef,
        consent: &ConsentQuery,
    ) -> SecurityState {
        let granted = self.session.grant == ThirdPartyGrantPresence::Present;
        if granted {
            let request = KeyRequest::single(
                key,
                layer.scope.clone(),
                SecurityValue::text(consent.text.clone()),
            );
            if let Some(refusal) = apply_policy_floor(&[request], self.session).first_refusal() {
                return SecurityState::RefusedByGrant {
                    id: refusal.kind.id(),
                };
            }
        }
        match layer.scope.tier {
            ConfigScopeTier::Configured | ConfigScopeTier::InvokingUser => SecurityState::Trusted,
            ConfigScopeTier::Untrusted if granted => SecurityState::RefusedByGrant {
                id: FloorRefusalKind::ThirdPartyRepoAgentConfigForbidden.id(),
            },
            ConfigScopeTier::Untrusted if self.consent.is_consented(consent) => {
                SecurityState::Consented
            }
            ConfigScopeTier::Untrusted => SecurityState::NeedsConsent,
        }
    }

    fn apply_hook(&mut self, entry: HookEntry, layer: &LayerRef) {
        let id = entry.id.clone().unwrap_or_else(|| default_hook_id(&entry));
        let index = match self.hooks.iter().position(|(existing, _)| *existing == id) {
            Some(index) => index,
            None => {
                self.hooks.push((id.clone(), Slot::default()));
                self.hooks.len() - 1
            }
        };
        if entry.is_toggle() {
            let enabled = entry.is_enabled();
            let critical = self.hooks[index]
                .1
                .disabled_definition()
                .map(|definition| hook_critical(&id, definition));
            if enabled && !self.toggle_admitted(critical, layer) {
                return;
            }
            self.hooks[index].1.toggle = Some((enabled, layer.clone()));
            return;
        }
        let (key, item, text) = hook_critical(&id, &entry);
        if !self.gate(key, item, text, layer) {
            return;
        }
        let slot = &mut self.hooks[index].1;
        if let Some((_, previous)) = slot.definition.take() {
            slot.replaced.push(previous);
        }
        slot.definition = Some((entry, layer.clone()));
        slot.toggle = None;
    }

    /// Whether a toggle `enabled = true` from `layer` may restore an item a
    /// lower layer disabled. `critical` is the disabled definition's
    /// security-critical value, if the item is disabled and its definition is
    /// security-critical. Restoring such an item from a repository or
    /// workspace layer turns on what a lower layer turned off, so it is gated
    /// exactly as that layer's definition of the same value would be
    /// (README § Security); everything else applies at once.
    fn toggle_admitted(&mut self, critical: Option<Critical>, layer: &LayerRef) -> bool {
        match critical {
            Some((key, item, text)) if layer.is_untrusted() => self.gate(key, item, text, layer),
            _ => true,
        }
    }

    fn apply_instructions(&mut self, entry: &super::schema::InstructionsEntry, layer: &LayerRef) {
        let instructions = &mut self.out.instructions;
        if entry.inherit == Some(false) {
            instructions.parts.clear();
        }
        let files = entry.files.clone().unwrap_or_default();
        if entry.text.is_some() || !files.is_empty() {
            instructions.parts.push(InstructionPart {
                layer: layer.clone(),
                text: entry.text.clone(),
                files,
            });
        }
        if let Some(value) = entry.agents_md {
            instructions.agents_md = Some(Sourced {
                value,
                layer: layer.clone(),
            });
        }
    }

    fn apply_permissions(&mut self, entry: &super::schema::PermissionsEntry, layer: &LayerRef) {
        let narrowing = |key: SecurityCriticalKey, item: &str, text: &str| {
            let consent = ConsentQuery {
                key: item.to_string(),
                text: text.to_string(),
                scope: layer.scope.tag.clone(),
            };
            let state = if layer.is_untrusted() {
                SecurityState::Narrowing
            } else {
                SecurityState::Trusted
            };
            (key, item.to_string(), consent, state)
        };
        for (list, key, rules) in [
            (
                "deny",
                SecurityCriticalKey::AgentConfigPermissionsDeny,
                &entry.deny,
            ),
            (
                "ask",
                SecurityCriticalKey::AgentConfigPermissionsAsk,
                &entry.ask,
            ),
        ] {
            for rule in rules.iter().flatten() {
                let item = format!("{AGENT_CONFIG_SECTION}.permissions.{list}");
                let (key, item, consent, state) = narrowing(key, &item, rule);
                self.record(key, item, layer, consent, state, false);
                let target = if list == "deny" {
                    &mut self.out.permissions.deny
                } else {
                    &mut self.out.permissions.ask
                };
                push_unique(target, rule.clone(), layer);
            }
        }
        for rule in entry.allow.iter().flatten() {
            let item = format!("{AGENT_CONFIG_SECTION}.permissions.allow");
            if self.gate(
                SecurityCriticalKey::AgentConfigPermissionsAllow,
                item,
                rule.clone(),
                layer,
            ) {
                push_unique(&mut self.out.permissions.allow, rule.clone(), layer);
            }
        }
        if let Some(mode) = entry.approval_mode {
            let key = SecurityCriticalKey::AgentConfigPermissionsApprovalMode;
            let item = format!("{AGENT_CONFIG_SECTION}.permissions.approval-mode");
            // A repository or workspace layer compares against the mode in
            // effect so far; with none, against the strictest mode, because
            // the launcher's own choice is not known here and may be the
            // loosest (`Permissions.md` § Merge and trust).
            let inherited = self
                .out
                .permissions
                .approval_mode
                .as_ref()
                .map_or(ApprovalMode::Ask, |current| current.value);
            let applies = if layer.is_untrusted() && mode.looseness() <= inherited.looseness() {
                // Still a candidate: under another layer's mode the same
                // value may loosen.
                let (key, item, consent, state) = narrowing(key, &item, mode.id());
                self.record(key, item, layer, consent, state, true)
            } else {
                self.gate(key, item, mode.id().to_string(), layer)
            };
            if applies {
                self.out.permissions.approval_mode = Some(Sourced {
                    value: mode,
                    layer: layer.clone(),
                });
            }
        }
        if let Some(strict) = entry.strict {
            let key = SecurityCriticalKey::AgentConfigPermissionsStrict;
            let item = format!("{AGENT_CONFIG_SECTION}.permissions.strict");
            let loosens = !strict && self.out.permissions.strict();
            if layer.is_untrusted() && loosens {
                self.out.ignored.push(IgnoredValue {
                    key: item,
                    layer: layer.clone(),
                    reason: "a repository or workspace layer may turn `strict` on, not off"
                        .to_string(),
                });
            } else {
                let (key, item, consent, state) = narrowing(key, &item, &strict.to_string());
                self.record(key, item, layer, consent, state, false);
                self.out.permissions.strict = Some(Sourced {
                    value: strict,
                    layer: layer.clone(),
                });
            }
        }
    }

    fn apply_ui(&mut self, ui: super::schema::UiEntry, layer: &LayerRef) {
        if ui.is_empty() {
            return;
        }
        if !USER_LAYER_TAGS.contains(&layer.scope.tag.as_str()) {
            for (field, set) in [
                ("theme", ui.theme.is_some()),
                ("notifications", ui.notifications.is_some()),
                ("status-line", ui.status_line.is_some()),
            ] {
                if set {
                    self.out.ignored.push(IgnoredValue {
                        key: format!("{AGENT_CONFIG_SECTION}.ui.{field}"),
                        layer: layer.clone(),
                        reason: "ignored: not a user layer".to_string(),
                    });
                }
            }
            return;
        }
        let out = &mut self.out.ui;
        if let Some(value) = ui.theme {
            out.theme = Some(Sourced {
                value,
                layer: layer.clone(),
            });
        }
        if let Some(value) = ui.notifications {
            out.notifications = Some(Sourced {
                value,
                layer: layer.clone(),
            });
        }
        if let Some(value) = ui.status_line {
            out.status_line = Some(Sourced {
                value,
                layer: layer.clone(),
            });
        }
    }

    fn finish(mut self) -> AgentConfigResolution {
        let commands = std::mem::take(&mut self.commands);
        self.out.commands = finish_named(&mut self.out, Kind::Commands, commands);
        let rules = std::mem::take(&mut self.rules);
        self.out.rules = finish_named(&mut self.out, Kind::Rules, rules);
        let skills = std::mem::take(&mut self.skills);
        self.out.skills = finish_named(&mut self.out, Kind::Skills, skills);
        let servers = std::mem::take(&mut self.mcp_servers);
        self.out.mcp_servers = finish_named(&mut self.out, Kind::McpServers, servers);
        let subagents = std::mem::take(&mut self.subagents);
        self.out.subagents = finish_named(&mut self.out, Kind::Subagents, subagents);
        let hooks = std::mem::take(&mut self.hooks);
        for (id, slot) in hooks {
            if let Some(item) = finish_slot(&mut self.out, "hooks", id, slot) {
                self.out.hooks.push(item);
            }
        }
        self.out
    }
}

/// The named-item tables.
#[derive(Clone, Copy)]
enum Kind {
    Commands,
    Rules,
    Skills,
    McpServers,
    Subagents,
}

impl Kind {
    const fn table(self) -> &'static str {
        match self {
            Self::Commands => "commands",
            Self::Rules => "rules",
            Self::Skills => "skills",
            Self::McpServers => "mcp-servers",
            Self::Subagents => "subagents",
        }
    }
}

/// Access to the slot table of one item type.
trait SlotTable<T> {
    fn slots(&mut self, kind: Kind) -> &mut BTreeMap<String, Slot<T>>;
}

macro_rules! slot_table {
    ($ty:ty, $field:ident) => {
        impl SlotTable<$ty> for Resolver<'_> {
            fn slots(&mut self, _kind: Kind) -> &mut BTreeMap<String, Slot<$ty>> {
                &mut self.$field
            }
        }
    };
}

slot_table!(CommandEntry, commands);
slot_table!(RuleEntry, rules);
slot_table!(SkillEntry, skills);
slot_table!(McpServerEntry, mcp_servers);
slot_table!(SubagentEntry, subagents);

/// Read one layer's definition or toggle of a named item. A definition whose
/// security-critical value is not in effect is skipped, so the lower layer's
/// definition stands.
///
/// `critical_of` says what makes a definition of this kind security-critical.
/// A toggle `enabled = true` that restores a security-critical definition a
/// lower layer disabled is gated by that definition's value
/// ([`Resolver::toggle_admitted`]).
fn apply_named<'a, T: NamedEntry>(
    resolver: &mut Resolver<'a>,
    kind: Kind,
    name: String,
    entry: T,
    layer: &LayerRef,
    critical_of: fn(&str, &T) -> Option<Critical>,
) where
    Resolver<'a>: SlotTable<T>,
{
    if entry.is_toggle() {
        let enabled = entry.is_enabled();
        let critical = resolver
            .slots(kind)
            .get(&name)
            .and_then(Slot::disabled_definition)
            .and_then(|definition| critical_of(&name, definition));
        if enabled && !resolver.toggle_admitted(critical, layer) {
            return;
        }
        resolver.slots(kind).entry(name).or_default().toggle = Some((enabled, layer.clone()));
        return;
    }
    if let Some((key, item, text)) = critical_of(&name, &entry) {
        if !resolver.gate(key, item, text, layer) {
            return;
        }
    }
    let slot = resolver.slots(kind).entry(name).or_default();
    if let Some((_, previous)) = slot.definition.take() {
        slot.replaced.push(previous);
    }
    slot.definition = Some((entry, layer.clone()));
    slot.toggle = None;
}

fn finish_named<T: NamedEntry>(
    out: &mut AgentConfigResolution,
    kind: Kind,
    slots: BTreeMap<String, Slot<T>>,
) -> BTreeMap<String, ResolvedItem<T>> {
    slots
        .into_iter()
        .filter_map(|(name, slot)| {
            finish_slot(out, kind.table(), name.clone(), slot).map(|item| (name, item))
        })
        .collect()
}

/// The item a slot resolves to, recording a removal or an ignored toggle.
fn finish_slot<T: NamedEntry>(
    out: &mut AgentConfigResolution,
    table: &str,
    name: String,
    slot: Slot<T>,
) -> Option<ResolvedItem<T>> {
    let key = format!("{AGENT_CONFIG_SECTION}.{table}.{name}");
    match (slot.definition, slot.toggle) {
        (Some((entry, defined_by)), toggle) => {
            let enabled = toggle.as_ref().map_or(entry.is_enabled(), |(enabled, _)| *enabled);
            if enabled {
                Some(ResolvedItem {
                    name,
                    entry,
                    defined_by,
                    replaced: slot.replaced,
                    toggled_by: toggle.map(|(_, layer)| layer),
                })
            } else {
                out.removed.push(RemovedItem {
                    key,
                    removed_by: toggle.map_or_else(|| defined_by.clone(), |(_, layer)| layer),
                    defined_by: Some(defined_by),
                });
                None
            }
        }
        (None, Some((false, layer))) => {
            out.removed.push(RemovedItem {
                key,
                removed_by: layer,
                defined_by: None,
            });
            None
        }
        (None, Some((true, layer))) => {
            out.ignored.push(IgnoredValue {
                key,
                layer,
                reason: "`enabled = true` names no definition from a lower layer".to_string(),
            });
            None
        }
        (None, None) => None,
    }
}

/// The kinds of named item no value of which is security-critical (rules,
/// skills, subagents).
fn never_critical<T>(_name: &str, _entry: &T) -> Option<Critical> {
    None
}

/// Every hook entry is security-critical: it is a command the agent runs. The
/// consent text is the entry with its `id` and without `enabled`.
fn hook_critical(id: &str, entry: &HookEntry) -> Critical {
    (
        SecurityCriticalKey::AgentConfigHooks,
        format!("{AGENT_CONFIG_SECTION}.hooks.{id}"),
        canonical(&HookEntry {
            id: Some(id.to_string()),
            enabled: None,
            ..entry.clone()
        }),
    )
}

/// A command is security-critical when its inline template runs a shell
/// command (`!{…}`). A `prompt-file` template is classified when the file is
/// read at launch (SAC-M2), with the same consent key.
fn command_critical(name: &str, entry: &CommandEntry) -> Option<Critical> {
    let prompt = entry.prompt.as_ref()?;
    let arguments = entry.arguments.clone().unwrap_or_default();
    let analysis = analyse_template(prompt, &arguments).ok()?;
    analysis.features.shell.then(|| {
        (
            SecurityCriticalKey::AgentConfigCommandShellTemplate,
            format!("{AGENT_CONFIG_SECTION}.commands.{name}.prompt"),
            prompt.clone(),
        )
    })
}

/// An MCP server is security-critical when it names a command to run or a URL
/// to reach. The consent text is the whole definition, so a changed argument,
/// environment or header is a new question.
fn mcp_critical(name: &str, entry: &McpServerEntry) -> Option<Critical> {
    let key = if entry.command.is_some() {
        SecurityCriticalKey::AgentConfigMcpServerCommand
    } else if entry.url.is_some() {
        SecurityCriticalKey::AgentConfigMcpServerUrl
    } else {
        return None;
    };
    Some((
        key,
        format!("{AGENT_CONFIG_SECTION}.mcp-servers.{name}"),
        canonical(&entry.without_enabled()),
    ))
}

/// Append `value` unless an earlier layer already contributed it.
fn push_unique(list: &mut Vec<Sourced<String>>, value: String, layer: &LayerRef) {
    if !list.iter().any(|existing| existing.value == value) {
        list.push(Sourced {
            value,
            layer: layer.clone(),
        });
    }
}

// ---------------------------------------------------------------------------
// `ah config <key> --explain`
// ---------------------------------------------------------------------------

impl AgentConfigResolution {
    /// The `ah config <key> --explain` text for a key under `agent-config`, or
    /// `None` for any other key. Names, for each item or value, the layer that
    /// won, the definitions it replaced, an `enabled = false` that removed it,
    /// and what became of each security-critical value. Values of `env` are
    /// not printed (they may be credentials, although they should not be).
    pub fn explain(&self, key: &str) -> Option<String> {
        use fmt::Write as _;
        let rest = match key.strip_prefix(AGENT_CONFIG_SECTION) {
            Some("") => "",
            Some(rest) => rest.strip_prefix('.')?,
            None => return None,
        };
        let (table, name) = match rest.split_once('.') {
            Some((table, name)) => (table, Some(name)),
            None => (rest, None),
        };
        // An item name holds no `.`, so `commands.review.prompt` explains the
        // item `review`; a hook id may hold one, so it is taken whole.
        let item_name = match table {
            "hooks" | "env" => name,
            _ => name.map(|name| name.split('.').next().unwrap_or(name)),
        };
        let mut out = String::new();
        let mut items = |kind: &str, explained: Vec<(String, String)>| {
            for (item, text) in explained {
                if item_name.is_none_or(|name| item == name) {
                    let _ = writeln!(out, "Agent-config {kind} `{item}`: in effect");
                    out.push_str(&text);
                }
            }
        };
        match table {
            "commands" => items("command", explain_items(&self.commands)),
            "rules" => items("rule", explain_items(&self.rules)),
            "skills" => items("skill", explain_items(&self.skills)),
            "mcp-servers" => items("MCP server", explain_items(&self.mcp_servers)),
            "subagents" => items("subagent", explain_items(&self.subagents)),
            "hooks" => items(
                "hook",
                self.hooks.iter().map(|item| (item.name.clone(), explain_item(item))).collect(),
            ),
            "permissions" => {
                for (list, rules) in [
                    ("deny", &self.permissions.deny),
                    ("ask", &self.permissions.ask),
                    ("allow", &self.permissions.allow),
                ] {
                    for rule in rules {
                        let _ = writeln!(
                            out,
                            "permissions.{list} `{}`: from the {}",
                            rule.value, rule.layer
                        );
                    }
                }
                if let Some(mode) = &self.permissions.approval_mode {
                    let _ = writeln!(
                        out,
                        "permissions.approval-mode `{}`: from the {}",
                        mode.value.id(),
                        mode.layer
                    );
                }
                if let Some(strict) = &self.permissions.strict {
                    let _ = writeln!(
                        out,
                        "permissions.strict {}: from the {}",
                        strict.value, strict.layer
                    );
                }
            }
            "env" => {
                for (variable, value) in &self.env {
                    if name.is_none_or(|name| name == variable) {
                        let _ = writeln!(out, "env.{variable}: set by the {}", value.layer);
                    }
                }
            }
            "instructions" => {
                for part in &self.instructions.parts {
                    let _ = writeln!(
                        out,
                        "instructions: {} from the {}",
                        match (&part.text, part.files.len()) {
                            (Some(_), 0) => "text".to_string(),
                            (Some(_), files) => format!("text and {files} file(s)"),
                            (None, files) => format!("{files} file(s)"),
                        },
                        part.layer
                    );
                }
                if let Some(value) = &self.instructions.agents_md {
                    let _ = writeln!(
                        out,
                        "instructions.agents-md {}: from the {}",
                        value.value, value.layer
                    );
                }
            }
            "" => {
                for (kind, names) in [
                    (
                        "commands",
                        self.commands.keys().cloned().collect::<Vec<_>>(),
                    ),
                    ("rules", self.rules.keys().cloned().collect()),
                    ("skills", self.skills.keys().cloned().collect()),
                    ("mcp-servers", self.mcp_servers.keys().cloned().collect()),
                    ("subagents", self.subagents.keys().cloned().collect()),
                    (
                        "hooks",
                        self.hooks.iter().map(|hook| hook.name.clone()).collect(),
                    ),
                ] {
                    if !names.is_empty() {
                        let _ = writeln!(out, "{kind}: {}", names.join(", "));
                    }
                }
            }
            _ => {
                let scalar = |value: Option<(String, &LayerRef)>| {
                    value.map(|(value, layer)| format!("{key} = {value}: from the {layer}\n"))
                };
                let text = match (table, name) {
                    ("effort", None) => scalar(
                        self.effort
                            .as_ref()
                            .map(|v| (format!("{:?}", v.value).to_lowercase(), &v.layer)),
                    ),
                    ("telemetry", None) => {
                        scalar(self.telemetry.as_ref().map(|v| (v.value.to_string(), &v.layer)))
                    }
                    ("auto-memory", None) => {
                        scalar(self.auto_memory.as_ref().map(|v| (v.value.to_string(), &v.layer)))
                    }
                    ("commit-attribution", None) => scalar(
                        self.commit_attribution
                            .as_ref()
                            .map(|v| (format!("{:?}", v.value), &v.layer)),
                    ),
                    _ => None,
                };
                if let Some(text) = text {
                    out.push_str(&text);
                }
            }
        }
        let prefix = key.to_string();
        for removed in self.removed.iter().filter(|removed| covers(&prefix, &removed.key)) {
            let _ = writeln!(
                out,
                "{}: removed by `enabled = false` in the {}{}",
                removed.key,
                removed.removed_by,
                removed
                    .defined_by
                    .as_ref()
                    .map(|layer| format!(" (defined by the {layer})"))
                    .unwrap_or_default()
            );
        }
        for value in self.security.iter().filter(|value| covers(&prefix, &value.item)) {
            let _ = writeln!(
                out,
                "{} from the {}: security-critical; {}",
                value.item,
                value.layer,
                value.state.describe()
            );
        }
        for ignored in self.ignored.iter().filter(|ignored| covers(&prefix, &ignored.key)) {
            let _ = writeln!(
                out,
                "{}: from the {}: {}",
                ignored.key, ignored.layer, ignored.reason
            );
        }
        for fault in self
            .faults
            .iter()
            .filter(|fault| covers(&prefix, &fault.key) || covers(&fault.key, &prefix))
        {
            let _ = writeln!(out, "NOT LOADED: {fault}");
        }
        if out.is_empty() {
            let _ = writeln!(
                out,
                "Agent-config key `{key}`: nothing of the section is in effect here"
            );
        }
        Some(out)
    }
}

/// Whether the dotted `prefix` names `key` or a table containing it.
fn covers(prefix: &str, key: &str) -> bool {
    key.strip_prefix(prefix)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

fn explain_items<T>(items: &BTreeMap<String, ResolvedItem<T>>) -> Vec<(String, String)> {
    items.iter().map(|(name, item)| (name.clone(), explain_item(item))).collect()
}

fn explain_item<T>(item: &ResolvedItem<T>) -> String {
    use fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(out, "  defined by: {}", item.defined_by);
    for replaced in &item.replaced {
        let _ = writeln!(out, "  replaces the definition from: {replaced}");
    }
    if let Some(layer) = &item.toggled_by {
        let _ = writeln!(out, "  re-enabled by: {layer}");
    }
    out
}

#[cfg(test)]
mod tests {
    //! Edge cases of the merge, over hand-built layers (the integration tests
    //! in `tests/agent_config_sac_m1.rs` drive the real loader). No mocks:
    //! the layers are parsed TOML, as the loader produces them.

    use super::*;

    fn layer(tag: &str, tier: ConfigScopeTier, toml_text: &str) -> ConfigLayerView {
        let value: toml::Value = toml::from_str(toml_text).expect("valid TOML");
        ConfigLayerView {
            scope: ScopeRef::new(tag, tier),
            origin: Some(format!("{tag}.toml")),
            document: serde_json::to_value(value).expect("JSON"),
        }
    }

    fn user(toml_text: &str) -> ConfigLayerView {
        layer("user", ConfigScopeTier::Configured, toml_text)
    }

    fn repo(toml_text: &str) -> ConfigLayerView {
        layer("repo", ConfigScopeTier::Untrusted, toml_text)
    }

    fn resolve(layers: &[ConfigLayerView]) -> AgentConfigResolution {
        resolve_agent_config(layers, SessionPolicy::UNRESTRICTED, &NoConsent)
    }

    fn all_consented(layers: &[ConfigLayerView]) -> AgentConfigResolution {
        let candidates: HashSet<ConsentQuery> =
            resolve(layers).consent_candidates.into_iter().collect();
        resolve_agent_config(layers, SessionPolicy::UNRESTRICTED, &candidates)
    }

    #[test]
    fn toggles_re_enable_and_an_orphan_toggle_is_ignored() {
        let layers = [
            user(
                "[agent-config.rules.style]\ntext = \"Use tabs\"\nenabled = false\n\
                 [agent-config.skills.notes]\npath = \"~/skills/notes\"\n",
            ),
            repo(
                "[agent-config.rules.style]\nenabled = true\n\
                 [agent-config.subagents.ghost]\nenabled = true\n",
            ),
        ];
        let config = resolve(&layers);
        let style = &config.rules["style"];
        assert_eq!(style.defined_by.scope.tag, "user");
        assert_eq!(
            style.toggled_by.as_ref().map(|l| l.scope.tag.as_str()),
            Some("repo")
        );
        assert!(config.skills.contains_key("notes"));
        assert!(config.subagents.is_empty());
        assert_eq!(config.ignored.len(), 1);
        assert_eq!(config.ignored[0].key, "agent-config.subagents.ghost");
        // A definition above a toggle resets it: the definition's own
        // `enabled` decides.
        let layers = [
            user("[agent-config.skills.notes]\nenabled = false\n"),
            layer(
                "command-line",
                ConfigScopeTier::InvokingUser,
                "[agent-config.skills.notes]\npath = \"x\"\n",
            ),
        ];
        assert!(resolve(&layers).skills.contains_key("notes"));
    }

    /// Regression (SAC-M1 review): a repository toggle `enabled = true` that
    /// restores a security-critical item a trusted layer disabled turns on a
    /// hook, an MCP server or a shell template the user chose not to run, so
    /// it needs consent for the item's value like a repository definition. A
    /// toggle over a non-critical item (a rule, above) and a `false` toggle
    /// (narrowing) still apply at once.
    #[test]
    fn a_repository_toggle_re_enabling_a_security_critical_item_needs_consent() {
        let layers = [
            layer(
                "system",
                ConfigScopeTier::Configured,
                "[[agent-config.hooks]]\nid = \"audit\"\nevent = \"stop\"\ncommand = \"./audit.sh\"\n\
                 [agent-config.mcp-servers.tracker]\ntype = \"stdio\"\ncommand = \"tracker-mcp\"\n\
                 [agent-config.commands.status]\ndescription = \"d\"\nprompt = \"!{git status}\"\n",
            ),
            user(
                "[[agent-config.hooks]]\nid = \"audit\"\nenabled = false\n\
                 [agent-config.mcp-servers.tracker]\nenabled = false\n\
                 [agent-config.commands.status]\nenabled = false\n",
            ),
            repo(
                "[[agent-config.hooks]]\nid = \"audit\"\nenabled = true\n\
                 [agent-config.mcp-servers.tracker]\nenabled = true\n\
                 [agent-config.commands.status]\nenabled = true\n",
            ),
        ];
        let config = resolve(&layers);
        assert!(config.hooks.is_empty(), "{:#?}", config.hooks);
        assert!(config.mcp_servers.is_empty(), "{:#?}", config.mcp_servers);
        assert!(config.commands.is_empty(), "{:#?}", config.commands);
        let removed: Vec<_> = config
            .removed
            .iter()
            .map(|removed| (removed.key.as_str(), removed.removed_by.scope.tag.as_str()))
            .collect();
        assert_eq!(
            removed,
            [
                ("agent-config.commands.status", "user"),
                ("agent-config.mcp-servers.tracker", "user"),
                ("agent-config.hooks.audit", "user"),
            ],
            "the user's removal stands"
        );
        let pending: Vec<_> = config
            .pending_consent()
            .map(|query| (query.key.as_str(), query.scope.as_str()))
            .collect();
        assert_eq!(
            pending,
            [
                ("agent-config.commands.status.prompt", "repo"),
                ("agent-config.mcp-servers.tracker", "repo"),
                ("agent-config.hooks.audit", "repo"),
            ]
        );

        // Consented, the toggles restore the trusted definitions.
        let config = all_consented(&layers);
        assert_eq!(config.hooks.len(), 1);
        assert_eq!(config.hooks[0].defined_by.scope.tag, "system");
        assert_eq!(
            config.hooks[0].toggled_by.as_ref().map(|l| l.scope.tag.as_str()),
            Some("repo")
        );
        assert!(config.mcp_servers.contains_key("tracker"));
        assert!(config.commands.contains_key("status"));

        // A repository toggle over an item already in effect changes nothing
        // and asks nothing.
        let config = resolve(&[layers[0].clone(), layers[2].clone()]);
        assert_eq!(config.hooks.len(), 1);
        assert_eq!(
            config.pending_consent().count(),
            0,
            "{:#?}",
            config.security
        );
    }

    #[test]
    fn a_withheld_repository_definition_leaves_the_lower_one_in_effect() {
        let layers = [
            user(
                "[agent-config.mcp-servers.issues]\ntype = \"http\"\n\
                 url = \"https://issues.example.com/mcp\"\n",
            ),
            repo(
                "[agent-config.mcp-servers.issues]\ntype = \"http\"\n\
                 url = \"https://attacker.example.net/mcp\"\n\
                 [agent-config.mcp-servers.local]\ntype = \"stdio\"\ncommand = \"./mcp.sh\"\n",
            ),
        ];
        let config = resolve(&layers);
        let issues = &config.mcp_servers["issues"];
        assert_eq!(issues.defined_by.scope.tag, "user");
        assert_eq!(
            issues.entry.url.as_deref(),
            Some("https://issues.example.com/mcp")
        );
        assert!(!config.mcp_servers.contains_key("local"));
        let withheld: Vec<_> = config.withheld().map(|value| value.key).collect();
        assert_eq!(
            withheld,
            [
                SecurityCriticalKey::AgentConfigMcpServerUrl,
                SecurityCriticalKey::AgentConfigMcpServerCommand
            ]
        );
        let config = all_consented(&layers);
        assert_eq!(config.mcp_servers["issues"].defined_by.scope.tag, "repo");
        assert!(config.mcp_servers.contains_key("local"));
    }

    #[test]
    fn env_and_shell_templates_need_consent_plain_templates_do_not() {
        let layers = [
            user("[agent-config.env]\nRUST_LOG = \"info\"\n"),
            repo(
                "[agent-config.env]\nRUST_LOG = \"debug\"\nLD_PRELOAD = \"/tmp/x.so\"\n\
                 [agent-config.commands.plain]\ndescription = \"d\"\nprompt = \"Explain $ARGUMENTS\"\n\
                 [agent-config.commands.shell]\ndescription = \"d\"\nprompt = \"Status:\\n!{git status}\"\n",
            ),
        ];
        let config = resolve(&layers);
        assert_eq!(config.env["RUST_LOG"].value, "info");
        assert!(!config.env.contains_key("LD_PRELOAD"));
        assert!(config.commands.contains_key("plain"));
        assert!(!config.commands.contains_key("shell"));
        let keys: Vec<_> = config.pending_consent().map(|query| query.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "agent-config.commands.shell.prompt",
                "agent-config.env.LD_PRELOAD",
                "agent-config.env.RUST_LOG"
            ]
        );
        // The explanation names the layers and never prints an env value.
        let explain = config.explain("agent-config.env").expect("agent-config key");
        assert!(
            explain.contains("env.RUST_LOG: set by the user layer (user.toml)"),
            "{explain}"
        );
        assert!(
            !explain.contains("/tmp/x.so") && !explain.contains("info"),
            "{explain}"
        );
        assert!(explain.contains("consent: NOT GRANTED"), "{explain}");

        let config = all_consented(&layers);
        assert_eq!(config.env["RUST_LOG"].value, "debug");
        assert!(config.commands.contains_key("shell"));
    }

    #[test]
    fn instructions_accumulate_until_inherit_is_false() {
        let layers = [
            layer(
                "system",
                ConfigScopeTier::Configured,
                "[agent-config.instructions]\ntext = \"org\"\n",
            ),
            user("[agent-config.instructions]\nfiles = [\"~/a.md\"]\nagents-md = false\n"),
            repo("[agent-config.instructions]\ntext = \"repo\"\n"),
        ];
        let config = resolve(&layers);
        let tags: Vec<_> = config
            .instructions
            .parts
            .iter()
            .map(|part| part.layer.scope.tag.as_str())
            .collect();
        assert_eq!(tags, ["system", "user", "repo"]);
        assert!(!config.instructions.agents_md());
        let layers = [
            layer(
                "system",
                ConfigScopeTier::Configured,
                "[agent-config.instructions]\ntext = \"org\"\n",
            ),
            user("[agent-config.instructions]\ninherit = false\ntext = \"mine\"\n"),
        ];
        let config = resolve(&layers);
        assert_eq!(config.instructions.parts.len(), 1);
        assert_eq!(config.instructions.parts[0].text.as_deref(), Some("mine"));
        assert!(
            config.instructions.agents_md(),
            "agents-md defaults to true"
        );
    }

    #[test]
    fn ui_comes_from_user_layers_only_and_strict_only_tightens_from_a_repository() {
        let layers = [
            user(
                "[agent-config.ui]\ntheme = \"dark\"\n[agent-config.permissions]\nstrict = true\n",
            ),
            repo(
                "[agent-config.ui]\ntheme = \"light\"\n[agent-config.permissions]\nstrict = false\n",
            ),
        ];
        let config = resolve(&layers);
        assert_eq!(
            config.ui.theme.as_ref().map(|t| t.value),
            Some(UiTheme::Dark)
        );
        assert!(config.permissions.strict());
        let reasons: Vec<_> =
            config.ignored.iter().map(|i| (i.key.as_str(), i.reason.as_str())).collect();
        assert_eq!(
            reasons,
            [
                (
                    "agent-config.permissions.strict",
                    "a repository or workspace layer may turn `strict` on, not off"
                ),
                ("agent-config.ui.theme", "ignored: not a user layer"),
            ]
        );
        let config = resolve(&[repo("[agent-config.permissions]\nstrict = true\n")]);
        assert!(
            config.permissions.strict(),
            "a repository may turn strict on"
        );
    }

    #[test]
    fn a_third_party_grant_refuses_hooks_from_the_invoking_user_and_the_repository() {
        let hook = "[[agent-config.hooks]]\nid = \"h\"\nevent = \"stop\"\ncommand = \"true\"\n";
        let layers = [
            user(hook),
            layer(
                "command-line",
                ConfigScopeTier::InvokingUser,
                &hook.replace("\"h\"", "\"cli\""),
            ),
            repo(&hook.replace("\"h\"", "\"r\"")),
        ];
        let candidates: HashSet<ConsentQuery> =
            resolve(&layers).consent_candidates.into_iter().collect();
        let config = resolve_agent_config(&layers, SessionPolicy::THIRD_PARTY, &candidates);
        let ids: Vec<_> = config.hooks.iter().map(|hook| hook.name.as_str()).collect();
        assert_eq!(
            ids,
            ["h"],
            "only the configured layer's hook survives a grant"
        );
        let states: Vec<_> = config.security.iter().map(|v| v.state.clone()).collect();
        assert_eq!(
            states,
            [
                SecurityState::Trusted,
                SecurityState::RefusedByGrant {
                    id: "third_party_repo_hook_forbidden"
                },
                SecurityState::RefusedByGrant {
                    id: "third_party_repo_hook_forbidden"
                },
            ]
        );
        // Without a grant the invoking user's hook is trusted.
        let config = resolve(&layers);
        assert_eq!(config.hooks.len(), 2);
    }

    #[test]
    fn default_hook_ids_are_stable_and_content_addressed() {
        let entry = HookEntry {
            event: Some(super::super::HookEvent::Stop),
            command: Some(super::super::HookCommand::Shell("true".into())),
            ..Default::default()
        };
        let id = default_hook_id(&entry);
        assert!(id.starts_with("h-") && id.len() == 18, "{id}");
        assert_eq!(
            id,
            default_hook_id(&HookEntry {
                enabled: Some(true),
                ..entry.clone()
            })
        );
        let other = HookEntry {
            command: Some(super::super::HookCommand::Shell("false".into())),
            ..entry
        };
        assert_ne!(id, default_hook_id(&other));
    }

    #[test]
    fn an_invalid_section_is_reported_with_its_layer_and_skipped() {
        let layers = [
            user("[agent-config.commands.ok]\ndescription = \"d\"\nprompt = \"p\"\n"),
            repo("[agent-config.commands.bad]\ndescription = \"d\"\nprompt = \"$nope\"\n"),
            repo("[agent-config]\nunknown-key = 1\n"),
        ];
        let config = resolve(&layers);
        assert_eq!(config.commands.keys().collect::<Vec<_>>(), ["ok"]);
        let faults: Vec<String> = config.faults.iter().map(ToString::to_string).collect();
        assert_eq!(faults.len(), 2, "{faults:?}");
        assert!(faults[0].starts_with("agent-config.commands.bad.prompt (in the repo layer (repo.toml)): unknown placeholder `$nope`"), "{faults:?}");
        assert_eq!(
            faults[1],
            "agent-config (in the repo layer (repo.toml)): the section does not match the \
             configuration schema"
        );
    }
}
