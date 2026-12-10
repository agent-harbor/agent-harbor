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
//!   (README § Security), recorded in the store `branch.post-create` uses; so
//!   does its `enabled = false`, as a toggle or in a definition, that
//!   switches off a hook the trusted layers put in effect.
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
    AgentConfigSection, AgentSandboxEntry, ApprovalMode, CommandEntry, CommitAttribution, Effort,
    HookEntry, KeymapValue, LspServerEntry, McpServerEntry, OutputStyleEntry, RuleEntry,
    SandboxFilesystem, SandboxNetwork, SkillEntry, SubagentEntry, ToolEnvInherit, TranscriptDetail,
    UiScreen, UiTheme,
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
    /// `read-other-agents`, when a layer set it.
    pub read_other_agents: Option<Sourced<bool>>,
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
    /// `vim-mode`.
    pub vim_mode: Option<Sourced<bool>>,
    /// `editor`.
    pub editor: Option<Sourced<Vec<String>>>,
    /// `screen`.
    pub screen: Option<Sourced<UiScreen>>,
    /// `show-thinking`.
    pub show_thinking: Option<Sourced<bool>>,
    /// `transcript-detail`.
    pub transcript_detail: Option<Sourced<TranscriptDetail>>,
    /// `show-costs`.
    pub show_costs: Option<Sourced<bool>>,
    /// `tips`.
    pub tips: Option<Sourced<bool>>,
}

/// The effective `agent-config.agents.<agent>`.
#[derive(Clone, Debug, Default)]
pub struct ResolvedAgentSettings {
    /// `model`.
    pub model: Option<Sourced<String>>,
    /// `effort`.
    pub effort: Option<Sourced<Effort>>,
    /// `fallback-models`.
    pub fallback_models: Option<Sourced<Vec<String>>>,
    /// `secondary-model`.
    pub secondary_model: Option<Sourced<String>>,
    /// `keymap` (user layers only, as the `ui.*` keys are).
    pub keymap: Option<Sourced<BTreeMap<String, KeymapValue>>>,
    /// The per-agent forms of the shared keys, resolved over the layers by
    /// the shared section's own rules (their dotted keys, consent and
    /// `--explain` lines name `agent-config.agents.<agent>.<key>`). Absent
    /// when no layer sets one. [`AgentConfigResolution::for_agent`] applies
    /// them over the shared values.
    pub forms: Option<Box<AgentConfigResolution>>,
    /// The agent's own keys in effect (`Agent-Specific.md` § Per-agent keys),
    /// as JSON, by key relative to `agent-config.agents.<agent>.`; a keyed
    /// map's entries as `<key>.<name>` (`formatters.black`).
    pub specific: BTreeMap<String, Sourced<serde_json::Value>>,
    /// The native pass-through in effect, by target: `native`, or
    /// `native-files.<id>`. Each leaf from the highest layer that sets it.
    pub native: BTreeMap<String, Vec<NativeLeaf>>,
}

/// One leaf of the native pass-through (`Agent-Specific.md` § The native
/// pass-through): a scalar or an array at a path of the agent's settings
/// document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeLeaf {
    /// The path's segments (a quoted TOML key with dots is one segment).
    pub path: Vec<String>,
    /// The value, as JSON (converted to the target's format at delivery).
    pub value: serde_json::Value,
    /// The layer that set it.
    pub layer: LayerRef,
}

impl NativeLeaf {
    /// The path as the report and the consent key spell it.
    pub fn dotted(&self) -> String {
        super::launcher_owned::dotted_native_path(&self.path)
    }
}

/// One use of a deprecated alias (`README.md` § Shared first).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeprecatedUse {
    /// The deprecated key as written (`agent-config.agents.qwen.side-models.fast`).
    pub key: String,
    /// The key it stands for (`agent-config.agents.qwen.secondary-model`).
    pub replacement: String,
    /// The last release that accepts it.
    pub accepted_until: &'static str,
    /// The layer that wrote it.
    pub layer: LayerRef,
}

impl DeprecatedUse {
    /// The deprecation line `ah config` and the launch report print.
    pub fn describe(&self) -> String {
        format!(
            "deprecated: `{}` is the agent-specific spelling of `{}`, accepted until {}; \
             use `{}`",
            self.key, self.replacement, self.accepted_until, self.replacement
        )
    }
}

/// Which form supplied a value an agent receives (`README.md` § Per-agent
/// forms and precedence: "The launch report names the form that supplied
/// each delivered value"), recorded by [`AgentConfigResolution::for_agent`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormNote {
    /// The shared key (`agent-config.web-search`).
    pub key: String,
    /// The per-agent key that supplied the value
    /// (`agent-config.agents.codex.web-search`).
    pub per_agent_key: String,
    /// Its layer.
    pub layer: LayerRef,
    /// The shared value it shadows for this agent (its JSON text and layer),
    /// if one is set. For a list merged as a union nothing is shadowed: the
    /// per-agent entries are added.
    pub shadowed: Option<(String, LayerRef)>,
}

/// The effective `agent-config.tool-environment`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedToolEnvironment {
    /// `inherit`, when a layer in effect set it.
    pub inherit: Option<Sourced<ToolEnvInherit>>,
    /// `exclude`, when a layer in effect set it.
    pub exclude: Option<Sourced<Vec<String>>>,
}

/// The effective `agent-config.agent-sandbox`
/// (`Agent-Sandbox.md` § Merge and trust): each field the strictest value
/// any layer asked for, or a looser one a trusted (or consented) layer set;
/// the lists are unions over the layers whose entries are in effect.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedAgentSandbox {
    /// `enabled`.
    pub enabled: Option<Sourced<bool>>,
    /// `filesystem`.
    pub filesystem: Option<Sourced<SandboxFilesystem>>,
    /// `writable-paths`: every trusted layer's, and the consented entries of
    /// repository and workspace layers.
    pub writable_paths: Vec<Sourced<String>>,
    /// `denied-paths`: the union over every layer.
    pub denied_paths: Vec<Sourced<String>>,
    /// `network`.
    pub network: Option<Sourced<SandboxNetwork>>,
    /// `allowed-domains`, as `writable-paths`.
    pub allowed_domains: Vec<Sourced<String>>,
    /// `denied-domains`: the union over every layer.
    pub denied_domains: Vec<Sourced<String>>,
    /// `auto-allow-shell`.
    pub auto_allow_shell: Option<Sourced<bool>>,
    /// `strict`.
    pub strict: Option<Sourced<bool>>,
}

impl ResolvedAgentSandbox {
    /// Whether no field is in effect.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    /// `strict` (default `false`).
    pub fn strict(&self) -> bool {
        self.strict.as_ref().is_some_and(|value| value.value)
    }
}

/// The effective `agent-config.lsp`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResolvedLsp {
    /// `enabled`, when a layer set it.
    pub enabled: Option<Sourced<bool>>,
    /// Servers in effect, by name.
    pub servers: BTreeMap<String, ResolvedItem<LspServerEntry>>,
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
    /// `checkpointing`.
    pub checkpointing: Option<Sourced<bool>>,
    /// `compaction.auto`.
    pub compaction_auto: Option<Sourced<bool>>,
    /// `compaction.threshold`.
    pub compaction_threshold: Option<Sourced<f64>>,
    /// `context-window`.
    pub context_window: Option<Sourced<u64>>,
    /// `max-turns`.
    pub max_turns: Option<Sourced<u32>>,
    /// `headless-timeout`.
    pub headless_timeout: Option<Sourced<String>>,
    /// `session-retention-days`.
    pub session_retention_days: Option<Sourced<u32>>,
    /// `prompt-history`.
    pub prompt_history: Option<Sourced<bool>>,
    /// `session-titles`.
    pub session_titles: Option<Sourced<bool>>,
    /// `ask-user`.
    pub ask_user: Option<Sourced<bool>>,
    /// `output-style`.
    pub output_style: Option<Sourced<String>>,
    /// Output styles in effect, by name.
    pub output_styles: BTreeMap<String, ResolvedItem<OutputStyleEntry>>,
    /// `disabled-tools` (the highest layer's list).
    pub disabled_tools: Option<Sourced<Vec<String>>>,
    /// `subagent-delegation`.
    pub subagent_delegation: Option<Sourced<bool>>,
    /// `web-search`.
    pub web_search: Option<Sourced<bool>>,
    /// `web-fetch`.
    pub web_fetch: Option<Sourced<bool>>,
    /// `shell`, when a layer in effect set it.
    pub shell: Option<Sourced<String>>,
    /// `shell-timeout-secs`.
    pub shell_timeout_secs: Option<Sourced<u32>>,
    /// `tool-environment`.
    pub tool_environment: ResolvedToolEnvironment,
    /// `additional-directories`: the union over the layers whose entries are
    /// in effect.
    pub additional_directories: Vec<Sourced<String>>,
    /// `dangerous-command-guard`.
    pub dangerous_command_guard: Option<Sourced<bool>>,
    /// `agent-sandbox`.
    pub agent_sandbox: ResolvedAgentSandbox,
    /// `lsp`.
    pub lsp: ResolvedLsp,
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
    /// The uses of a deprecated alias, each reported by `ah config` and the
    /// launch report.
    pub deprecated: Vec<DeprecatedUse>,
    /// In a resolution projected for one agent ([`Self::for_agent`]), the
    /// values its per-agent forms supplied; empty otherwise.
    pub forms_applied: Vec<FormNote>,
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
    let mut resolver = Resolver::new(session, consent, AGENT_CONFIG_SECTION.to_string());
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
    /// The item as the trusted layers (those whose values apply without
    /// consent: every layer not of the untrusted tier,
    /// [`LayerRef::is_untrusted`]) left it: their latest definition, and
    /// whether their latest word on it (a toggle, else that definition's own
    /// `enabled`) leaves it enabled. An untrusted layer never changes it, so
    /// it is the same whatever consent says, and a definition of such a layer
    /// that replaced the trusted one does not hide it.
    trusted: Option<(T, bool)>,
}

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Self {
            definition: None,
            replaced: Vec::new(),
            toggle: None,
            trusted: None,
        }
    }
}

impl<T: NamedEntry> Slot<T> {
    /// Whether the layers read so far leave the definition enabled (a toggle
    /// decides, else the definition's own `enabled`); `None` without one.
    fn enabled(&self) -> Option<bool> {
        let (entry, _) = self.definition.as_ref()?;
        Some(self.toggle.as_ref().map_or(entry.is_enabled(), |(enabled, _)| *enabled))
    }

    /// The definition so far, when the layers read so far leave it disabled
    /// (by a toggle `enabled = false`, or by its own `enabled = false`).
    fn disabled_definition(&self) -> Option<&T> {
        let (entry, _) = self.definition.as_ref()?;
        (self.enabled() == Some(false)).then_some(entry)
    }

    /// The trusted layers' definition, while both they and the layers read so
    /// far leave the item enabled: what switching it off takes away from a
    /// trusted layer, through whichever entry now stands in for it.
    fn trusted_in_effect(&self) -> Option<&T> {
        let (definition, enabled) = self.trusted.as_ref()?;
        (*enabled && self.enabled() == Some(true)).then_some(definition)
    }

    /// The disabled definition a toggle `enabled = true` would turn back on,
    /// unless it is the trusted layers' own and they leave it enabled: then
    /// only an untrusted layer switched it off, and turning it back on
    /// returns to what they put in effect.
    fn restored_definition(&self) -> Option<&T> {
        let entry = self.disabled_definition()?;
        let (_, defined_by) = self.definition.as_ref()?;
        let trusted_leave_it_on = matches!(self.trusted, Some((_, true)));
        (defined_by.is_untrusted() || !trusted_leave_it_on).then_some(entry)
    }

    /// Read `layer`'s definition: it replaces the definition so far and
    /// clears its toggle.
    fn define(&mut self, entry: T, layer: &LayerRef) {
        if !layer.is_untrusted() {
            self.trusted = Some((entry.clone(), entry.is_enabled()));
        }
        if let Some((_, previous)) = self.definition.take() {
            self.replaced.push(previous);
        }
        self.definition = Some((entry, layer.clone()));
        self.toggle = None;
    }

    /// Read `layer`'s toggle.
    fn set_toggle(&mut self, enabled: bool, layer: &LayerRef) {
        if let Some((_, trusted_enabled)) = self.trusted.as_mut().filter(|_| !layer.is_untrusted())
        {
            *trusted_enabled = enabled;
        }
        self.toggle = Some((enabled, layer.clone()));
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
    output_styles: BTreeMap<String, Slot<OutputStyleEntry>>,
    lsp_servers: BTreeMap<String, Slot<LspServerEntry>>,
    hooks: Vec<(String, Slot<HookEntry>)>,
    /// The dotted key the values read here live under: `agent-config` for the
    /// shared section, `agent-config.agents.<agent>` for an agent's per-agent
    /// forms, which this same resolver reads (`README.md` § Per-agent forms
    /// and precedence: "Each of the shared key, the per-agent key and the
    /// native leaf is resolved over the layers by the rules of this section").
    prefix: String,
    /// The per-agent forms of each agent, by canonical configuration name,
    /// each read by a resolver of its own over the same layers.
    forms: BTreeMap<&'static str, Resolver<'a>>,
}

/// The canonical JSON of an entry, its consent text.
fn canonical<T: serde::Serialize>(entry: &T) -> String {
    serde_json::to_string(entry).unwrap_or_default()
}

impl<'a> Resolver<'a> {
    fn new(session: SessionPolicy, consent: &'a dyn ConsentLookup, prefix: String) -> Self {
        Self {
            session,
            consent,
            out: AgentConfigResolution::default(),
            commands: BTreeMap::new(),
            rules: BTreeMap::new(),
            skills: BTreeMap::new(),
            mcp_servers: BTreeMap::new(),
            subagents: BTreeMap::new(),
            output_styles: BTreeMap::new(),
            lsp_servers: BTreeMap::new(),
            hooks: Vec::new(),
            prefix,
            forms: BTreeMap::new(),
        }
    }

    fn apply(&mut self, layer: &LayerRef, mut section: AgentConfigSection) {
        let section_promoted = Promoted::take(&mut section);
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
        for view in super::agents::agent_views(&section.agents) {
            self.apply_agent_table(view, layer);
        }
        for (tier, models) in [
            ("fast", section.model_tiers.fast),
            ("balanced", section.model_tiers.balanced),
            ("strongest", section.model_tiers.strongest),
        ] {
            for (agent, model) in models.into_iter().flatten() {
                // Keyed by the canonical name, so `agy` in one layer and
                // `antigravity-cli` in another are one value resolved by
                // precedence, and the report shows the canonical key.
                let agent = super::agents::canonical_agent(&agent).map_or(agent, str::to_string);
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
            let item = format!("{}.env.{name}", self.prefix);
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
        set(
            &mut self.out.context.read_other_agents,
            section.context.read_other_agents,
            layer,
        );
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
        self.apply_promoted(section_promoted, layer);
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
            // `true` restores a definition a lower layer disabled, and runs
            // it, unless that only returns to the trusted layers' own hook
            // (`Slot::restored_definition`); `false` may switch off a hook
            // the trusted layers put in effect (`hook_off_admitted`).
            let admitted = if enabled {
                let restored = self.hooks[index]
                    .1
                    .restored_definition()
                    .map(|definition| hook_critical(&id, definition));
                self.toggle_admitted(restored, layer)
            } else {
                self.hook_off_admitted(index, &id, layer)
            };
            if admitted {
                self.hooks[index].1.set_toggle(enabled, layer);
            }
            return;
        }
        // A definition runs its command, so it is gated by its own value;
        // with `enabled = false` it also switches off the hook it replaces
        // (`hook_off_admitted`). Both are asked in the same pass, so one
        // round of consent answers both.
        let (key, item, text) = hook_critical(&id, &entry);
        let defined = self.gate(key, item, text, layer);
        let switched_off = entry.is_enabled() || self.hook_off_admitted(index, &id, layer);
        if defined && switched_off {
            self.hooks[index].1.define(entry, layer);
        }
    }

    /// Whether `layer` may switch off hook `id` (slot `index`), by a toggle
    /// `enabled = false` or by a definition with it. While the trusted layers
    /// leave a hook in effect, switching it off takes their hook away, and
    /// with it their guard (a blocking event's `deny`) or audit, so it is
    /// gated as the removal of their definition ([`hook_removal_critical`]),
    /// even when a repository definition stands in for theirs. A hook no
    /// trusted layer leaves in effect (one a repository or workspace layer
    /// defined, or one already switched off) is switched off freely.
    fn hook_off_admitted(&mut self, index: usize, id: &str, layer: &LayerRef) -> bool {
        let removal = self.hooks[index]
            .1
            .trusted_in_effect()
            .map(|definition| hook_removal_critical(id, definition));
        self.toggle_admitted(removal, layer)
    }

    /// Whether a toggle from `layer` may change what a lower layer decided.
    /// `critical` is the security-critical value the toggle changes, if any:
    /// for `enabled = true`, the definition it restores, when a lower layer
    /// disabled it and it is security-critical; for a hook's
    /// `enabled = false`, the removal of the hook the trusted layers put in
    /// effect ([`Resolver::hook_off_admitted`]). From a repository or
    /// workspace layer such a toggle turns on what a lower layer turned off,
    /// or turns off what a trusted layer turned on, so it is gated as that
    /// layer's value (README § Security): it needs consent, and a third-party
    /// grant's floor refuses it. Everything else applies at once.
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
                let item = format!("{}.permissions.{list}", self.prefix);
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
            let item = format!("{}.permissions.allow", self.prefix);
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
            let item = format!("{}.permissions.approval-mode", self.prefix);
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
            let item = format!("{}.permissions.strict", self.prefix);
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
                ("vim-mode", ui.vim_mode.is_some()),
                ("editor", ui.editor.is_some()),
                ("screen", ui.screen.is_some()),
                ("show-thinking", ui.show_thinking.is_some()),
                ("transcript-detail", ui.transcript_detail.is_some()),
                ("show-costs", ui.show_costs.is_some()),
                ("tips", ui.tips.is_some()),
            ] {
                if set {
                    self.out.ignored.push(IgnoredValue {
                        key: format!("{}.ui.{field}", self.prefix),
                        layer: layer.clone(),
                        reason: "ignored: not a user layer".to_string(),
                    });
                }
            }
            return;
        }
        let out = &mut self.out.ui;
        set(&mut out.theme, ui.theme, layer);
        set(&mut out.notifications, ui.notifications, layer);
        set(&mut out.status_line, ui.status_line, layer);
        set(&mut out.vim_mode, ui.vim_mode, layer);
        set(&mut out.editor, ui.editor, layer);
        set(&mut out.screen, ui.screen, layer);
        set(&mut out.show_thinking, ui.show_thinking, layer);
        set(&mut out.transcript_detail, ui.transcript_detail, layer);
        set(&mut out.show_costs, ui.show_costs, layer);
        set(&mut out.tips, ui.tips, layer);
    }

    /// The keys SAC-M11 promoted: ordinary preferences, set by the highest
    /// layer that sets them; the security-critical ones gated here
    /// (README § Security: `shell`, `tool-environment`,
    /// `additional-directories`, `dangerous-command-guard` (monotonic),
    /// `agent-sandbox` (monotonic) and `lsp.servers.<name>`).
    fn apply_promoted(&mut self, promoted: Promoted, layer: &LayerRef) {
        let out = &mut self.out;
        set(&mut out.checkpointing, promoted.checkpointing, layer);
        set(&mut out.compaction_auto, promoted.compaction.auto, layer);
        set(
            &mut out.compaction_threshold,
            promoted.compaction.threshold,
            layer,
        );
        set(&mut out.context_window, promoted.context_window, layer);
        set(&mut out.max_turns, promoted.max_turns, layer);
        set(&mut out.headless_timeout, promoted.headless_timeout, layer);
        set(
            &mut out.session_retention_days,
            promoted.session_retention_days,
            layer,
        );
        set(&mut out.prompt_history, promoted.prompt_history, layer);
        set(&mut out.session_titles, promoted.session_titles, layer);
        set(&mut out.ask_user, promoted.ask_user, layer);
        set(&mut out.output_style, promoted.output_style, layer);
        set(&mut out.disabled_tools, promoted.disabled_tools, layer);
        set(
            &mut out.subagent_delegation,
            promoted.subagent_delegation,
            layer,
        );
        set(&mut out.web_search, promoted.web_search, layer);
        set(&mut out.web_fetch, promoted.web_fetch, layer);
        set(
            &mut out.shell_timeout_secs,
            promoted.shell_timeout_secs,
            layer,
        );
        for (name, entry) in promoted.output_styles {
            apply_named(self, Kind::OutputStyles, name, entry, layer, never_critical);
        }
        for (name, entry) in promoted.lsp_servers {
            apply_named(self, Kind::LspServers, name, entry, layer, lsp_critical);
        }
        set(&mut self.out.lsp.enabled, promoted.lsp_enabled, layer);
        if let Some(shell) = promoted.shell {
            let item = format!("{}.shell", self.prefix);
            if self.gate(
                SecurityCriticalKey::AgentConfigShell,
                item,
                shell.clone(),
                layer,
            ) {
                set(&mut self.out.shell, Some(shell), layer);
            }
        }
        if !promoted.tool_environment.is_empty() {
            let item = format!("{}.tool-environment", self.prefix);
            let text = canonical(&promoted.tool_environment);
            if self.gate(
                SecurityCriticalKey::AgentConfigToolEnvironment,
                item,
                text,
                layer,
            ) {
                let environment = &mut self.out.tool_environment;
                set(
                    &mut environment.inherit,
                    promoted.tool_environment.inherit,
                    layer,
                );
                set(
                    &mut environment.exclude,
                    promoted.tool_environment.exclude,
                    layer,
                );
            }
        }
        for path in promoted.additional_directories.into_iter().flatten() {
            let item = format!("{}.additional-directories", self.prefix);
            if self.gate(
                SecurityCriticalKey::AgentConfigAdditionalDirectories,
                item,
                path.clone(),
                layer,
            ) {
                push_unique(&mut self.out.additional_directories, path, layer);
            }
        }
        if let Some(guard) = promoted.dangerous_command_guard {
            // Monotonic, `true` the stricter value: compared with the value
            // in effect so far, or with `true` when no lower layer set one.
            let inherited = self.out.dangerous_command_guard.as_ref().is_none_or(|v| v.value);
            let narrows = guard || !inherited;
            if self.monotonic(
                SecurityCriticalKey::AgentConfigDangerousCommandGuard,
                format!("{}.dangerous-command-guard", self.prefix),
                guard.to_string(),
                narrows,
                layer,
            ) {
                set(&mut self.out.dangerous_command_guard, Some(guard), layer);
            }
        }
        self.apply_agent_sandbox(promoted.agent_sandbox, layer);
    }

    /// Record a monotonic value: one that only narrows (`narrows`) applies
    /// from any layer without consent; a looser one is gated as any
    /// security-critical value is.
    fn monotonic(
        &mut self,
        key: SecurityCriticalKey,
        item: String,
        text: String,
        narrows: bool,
        layer: &LayerRef,
    ) -> bool {
        if narrows {
            let consent = ConsentQuery {
                key: item.clone(),
                text,
                scope: layer.scope.tag.clone(),
            };
            let state = if layer.is_untrusted() {
                SecurityState::Narrowing
            } else {
                SecurityState::Trusted
            };
            // Still a candidate: under another layer's value the same value
            // may loosen.
            self.record(key, item, layer, consent, state, true)
        } else {
            self.gate(key, item, text, layer)
        }
    }

    /// `agent-config.agent-sandbox` (`Agent-Sandbox.md` § Merge and trust):
    /// each field is monotonic, compared with the value in effect so far or,
    /// when no lower layer set it, with the strictest value; the denied lists
    /// are unions, and each writable path or allowed domain of a repository
    /// or workspace layer needs consent.
    fn apply_agent_sandbox(&mut self, sandbox: AgentSandboxEntry, layer: &LayerRef) {
        let key = SecurityCriticalKey::AgentConfigAgentSandbox;
        let prefix = self.prefix.clone();
        let item = move |field: &str| format!("{prefix}.agent-sandbox.{field}");
        if let Some(enabled) = sandbox.enabled {
            let inherited = self.out.agent_sandbox.enabled.as_ref().is_none_or(|v| v.value);
            let narrows = enabled || !inherited;
            if self.monotonic(key, item("enabled"), enabled.to_string(), narrows, layer) {
                set(&mut self.out.agent_sandbox.enabled, Some(enabled), layer);
            }
        }
        if let Some(filesystem) = sandbox.filesystem {
            let inherited = self
                .out
                .agent_sandbox
                .filesystem
                .as_ref()
                .map_or(SandboxFilesystem::ReadOnly, |v| v.value);
            let text = canonical(&filesystem).trim_matches('"').to_string();
            if self.monotonic(
                key,
                item("filesystem"),
                text,
                filesystem <= inherited,
                layer,
            ) {
                set(
                    &mut self.out.agent_sandbox.filesystem,
                    Some(filesystem),
                    layer,
                );
            }
        }
        if let Some(network) = sandbox.network {
            let inherited =
                self.out.agent_sandbox.network.as_ref().map_or(SandboxNetwork::Off, |v| v.value);
            let text = canonical(&network).trim_matches('"').to_string();
            if self.monotonic(key, item("network"), text, network <= inherited, layer) {
                set(&mut self.out.agent_sandbox.network, Some(network), layer);
            }
        }
        if let Some(auto) = sandbox.auto_allow_shell {
            let inherited =
                self.out.agent_sandbox.auto_allow_shell.as_ref().is_some_and(|v| v.value);
            let narrows = !auto || inherited;
            if self.monotonic(
                key,
                item("auto-allow-shell"),
                auto.to_string(),
                narrows,
                layer,
            ) {
                set(
                    &mut self.out.agent_sandbox.auto_allow_shell,
                    Some(auto),
                    layer,
                );
            }
        }
        if let Some(strict) = sandbox.strict {
            if layer.is_untrusted() && !strict && self.out.agent_sandbox.strict() {
                self.out.ignored.push(IgnoredValue {
                    key: item("strict"),
                    layer: layer.clone(),
                    reason: "a repository or workspace layer may turn `strict` on, not off"
                        .to_string(),
                });
            } else {
                set(&mut self.out.agent_sandbox.strict, Some(strict), layer);
            }
        }
        for (field, entries) in [
            ("writable-paths", sandbox.writable_paths),
            ("allowed-domains", sandbox.allowed_domains),
        ] {
            for entry in entries.into_iter().flatten() {
                if self.gate(key, item(field), entry.clone(), layer) {
                    let list = if field == "writable-paths" {
                        &mut self.out.agent_sandbox.writable_paths
                    } else {
                        &mut self.out.agent_sandbox.allowed_domains
                    };
                    push_unique(list, entry, layer);
                }
            }
        }
        for entry in sandbox.denied_paths.into_iter().flatten() {
            push_unique(&mut self.out.agent_sandbox.denied_paths, entry, layer);
        }
        for entry in sandbox.denied_domains.into_iter().flatten() {
            push_unique(&mut self.out.agent_sandbox.denied_domains, entry, layer);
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
        let styles = std::mem::take(&mut self.output_styles);
        self.out.output_styles = finish_named(&mut self.out, Kind::OutputStyles, styles);
        let servers = std::mem::take(&mut self.lsp_servers);
        self.out.lsp.servers = finish_named(&mut self.out, Kind::LspServers, servers);
        let hooks = std::mem::take(&mut self.hooks);
        for (id, slot) in hooks {
            if let Some(item) = finish_slot(&mut self.out, "hooks", id, slot) {
                self.out.hooks.push(item);
            }
        }
        // Each agent's per-agent forms: their security decisions, consent
        // questions and ignored values join the task's (they are keyed by
        // the per-agent dotted key), and their values stay with the agent.
        let forms = std::mem::take(&mut self.forms);
        for (agent, form) in forms {
            let mut values = form.finish();
            self.out.security.append(&mut values.security);
            for query in values.consent_candidates.drain(..) {
                if !self.out.consent_candidates.contains(&query) {
                    self.out.consent_candidates.push(query);
                }
            }
            self.out.ignored.append(&mut values.ignored);
            self.out.removed.append(&mut values.removed);
            self.out.faults.append(&mut values.faults);
            self.out.agents.entry(agent.to_string()).or_default().forms = Some(Box::new(values));
        }
        self.out
    }
}

// ---------------------------------------------------------------------------
// `agent-config.agents.<agent>` (SAC-M12)
// ---------------------------------------------------------------------------

impl<'a> Resolver<'a> {
    /// One layer's table of one agent (`Agent-Specific.md` § The agent
    /// table): the per-agent-only keys, the per-agent forms (read by the
    /// agent's own resolver, so each form keeps its key's merge rule,
    /// monotonicity and consent), the agent's own keys and the native
    /// pass-through.
    fn apply_agent_table(&mut self, view: super::agents::AgentTableView, layer: &LayerRef) {
        let agent = view.agent;
        let base = format!("{AGENT_CONFIG_SECTION}.agents.{agent}");
        let user_layer = USER_LAYER_TAGS.contains(&layer.scope.tag.as_str());
        let only = view.per_agent_only;
        if let Some(keymap) = only.keymap {
            if user_layer {
                self.out.agents.entry(agent.to_string()).or_default().keymap = Some(Sourced {
                    value: keymap,
                    layer: layer.clone(),
                });
            } else {
                self.out.ignored.push(IgnoredValue {
                    key: format!("{base}.keymap"),
                    layer: layer.clone(),
                    reason: "ignored: not a user layer".to_string(),
                });
            }
        }
        let mut section = view.section;
        let slot = self.out.agents.entry(agent.to_string()).or_default();
        set(&mut slot.fallback_models, only.fallback_models, layer);
        set(&mut slot.secondary_model, only.secondary_model, layer);
        set(&mut slot.model, only.model, layer);
        // `effort` keeps its SAC-M7 home: the session-settings emitter
        // applies `agents.<agent>.effort` over `effort` itself.
        set(&mut slot.effort, section.effort.take(), layer);

        let mut specific = view.specific;
        for alias in super::agents::DEPRECATED_ALIASES.iter().filter(|alias| alias.agent == agent) {
            let Some(value) = take_json_path(&mut specific, alias.alias) else {
                continue;
            };
            self.out.deprecated.push(DeprecatedUse {
                key: format!("{base}.{}", alias.alias),
                replacement: format!("{base}.{}", alias.key),
                accepted_until: alias.accepted_until,
                layer: layer.clone(),
            });
            // The alias stands for a per-agent-only model key; the
            // validator refuses a layer that sets both spellings.
            if let (Some(model), "secondary-model") = (value.as_str(), alias.key) {
                let slot = self.out.agents.entry(agent.to_string()).or_default();
                set(&mut slot.secondary_model, Some(model.to_string()), layer);
            }
        }

        if section != AgentConfigSection::default() {
            let (session, consent) = (self.session, self.consent);
            self.forms
                .entry(agent)
                .or_insert_with(|| Resolver::new(session, consent, base.clone()))
                .apply(layer, section);
        }
        for (key, value) in specific {
            self.apply_specific(agent, &key, value, layer, user_layer);
        }
        self.apply_native(agent, "native", &view.native, layer);
        for (id, table) in &view.native_files {
            if let Some(table) = table.as_object() {
                self.apply_native(agent, &format!("native-files.{id}"), table, layer);
            }
        }
    }

    /// One of the agent's own keys (`Agent-Specific.md` § The agent table:
    /// merge, **U** and **SC**).
    fn apply_specific(
        &mut self,
        agent: &'static str,
        key: &str,
        value: serde_json::Value,
        layer: &LayerRef,
        user_layer: bool,
    ) {
        use super::agents::SpecificClass;
        // The schema admits only the agent's own keys; one the table does not
        // list would be a schema key the data forgot, which the SAC-M12 test
        // of the two catches.
        let Some(spec) = super::agents::specific_key(agent, key) else {
            return;
        };
        let dotted = format!("{AGENT_CONFIG_SECTION}.agents.{agent}.{key}");
        if spec.class == SpecificClass::UserOnly && !user_layer {
            self.out.ignored.push(IgnoredValue {
                key: dotted,
                layer: layer.clone(),
                reason: "ignored: not a user layer".to_string(),
            });
            return;
        }
        if spec.keyed {
            let entries = value.as_object().cloned().unwrap_or_default();
            for (name, entry) in entries {
                let item = format!("{dotted}.{name}");
                let slot_key = format!("{key}.{name}");
                let toggle_off = entry.as_object().is_some_and(|table| {
                    table.len() == 1
                        && table.get("enabled") == Some(&serde_json::Value::Bool(false))
                });
                if toggle_off {
                    let slot = self.out.agents.entry(agent.to_string()).or_default();
                    let defined_by = slot.specific.remove(&slot_key).map(|removed| removed.layer);
                    self.out.removed.push(RemovedItem {
                        key: item,
                        removed_by: layer.clone(),
                        defined_by,
                    });
                    continue;
                }
                if spec.class == SpecificClass::SecurityCritical
                    && !self.gate(
                        SecurityCriticalKey::AgentConfigAgentSpecific,
                        item,
                        canonical(&entry),
                        layer,
                    )
                {
                    continue;
                }
                let slot = self.out.agents.entry(agent.to_string()).or_default();
                slot.specific.insert(
                    slot_key,
                    Sourced {
                        value: entry,
                        layer: layer.clone(),
                    },
                );
            }
            return;
        }
        let applies = match spec.class {
            SpecificClass::Plain | SpecificClass::UserOnly => true,
            SpecificClass::SecurityCritical => self.gate(
                SecurityCriticalKey::AgentConfigAgentSpecific,
                dotted,
                canonical(&value),
                layer,
            ),
            SpecificClass::Monotonic(order) => {
                let rank = |value: &serde_json::Value| {
                    value.as_str().and_then(|text| order.iter().position(|o| *o == text))
                };
                let inherited = self
                    .out
                    .agents
                    .get(agent)
                    .and_then(|slot| slot.specific.get(key))
                    .and_then(|current| rank(&current.value))
                    .unwrap_or(0);
                let narrows = rank(&value).is_some_and(|rank| rank <= inherited);
                self.monotonic(
                    SecurityCriticalKey::AgentConfigAgentSpecific,
                    dotted,
                    canonical(&value),
                    narrows,
                    layer,
                )
            }
        };
        if applies {
            let slot = self.out.agents.entry(agent.to_string()).or_default();
            slot.specific.insert(
                key.to_string(),
                Sourced {
                    value,
                    layer: layer.clone(),
                },
            );
        }
    }

    /// The native pass-through of one target (`native` or
    /// `native-files.<id>`): per leaf, a launcher-owned leaf ignored, every
    /// other leaf security-critical, a higher layer's leaf replacing a lower
    /// layer's (and any leaf above or under it).
    fn apply_native(
        &mut self,
        agent: &'static str,
        target: &str,
        table: &serde_json::Map<String, serde_json::Value>,
        layer: &LayerRef,
    ) {
        let mut leaves = Vec::new();
        native_leaves(table, &mut Vec::new(), &mut leaves);
        for (path, value) in leaves {
            let dotted = super::launcher_owned::dotted_native_path(&path);
            let item = format!("{AGENT_CONFIG_SECTION}.agents.{agent}.{target}.{dotted}");
            if target == "native" {
                if let Some(owned) = super::launcher_owned::launcher_owned_path(agent, &path) {
                    self.out.ignored.push(IgnoredValue {
                        key: item,
                        layer: layer.clone(),
                        reason: format!(
                            "ignored (launcher-owned): the {agent} launcher writes `{}` for the \
                             session",
                            owned.join(".")
                        ),
                    });
                    continue;
                }
            }
            if !self.gate(
                SecurityCriticalKey::AgentConfigNative,
                item,
                canonical(&value),
                layer,
            ) {
                continue;
            }
            let slot = self.out.agents.entry(agent.to_string()).or_default();
            let leaves = slot.native.entry(target.to_string()).or_default();
            leaves.retain(|leaf| !paths_overlap(&leaf.path, &path));
            leaves.push(NativeLeaf {
                path,
                value,
                layer: layer.clone(),
            });
        }
    }
}

/// The leaves of a native table: every value that is not a table, at its
/// path. An empty table sets nothing.
fn native_leaves(
    table: &serde_json::Map<String, serde_json::Value>,
    prefix: &mut Vec<String>,
    out: &mut Vec<(Vec<String>, serde_json::Value)>,
) {
    for (key, value) in table {
        prefix.push(key.clone());
        match value {
            serde_json::Value::Object(inner) => native_leaves(inner, prefix, out),
            leaf => out.push((prefix.clone(), leaf.clone())),
        }
        prefix.pop();
    }
}

/// Whether one path is equal to, under or above the other.
fn paths_overlap(a: &[String], b: &[String]) -> bool {
    let common = a.len().min(b.len());
    a[..common] == b[..common]
}

/// Remove and return the value at a dotted path of a JSON object
/// (`side-models.fast`), leaving an emptied parent table out.
fn take_json_path(
    object: &mut serde_json::Map<String, serde_json::Value>,
    path: &str,
) -> Option<serde_json::Value> {
    match path.split_once('.') {
        None => object.remove(path),
        Some((head, rest)) => {
            let inner = object.get_mut(head)?.as_object_mut()?;
            let value = take_json_path(inner, rest);
            if inner.is_empty() {
                object.remove(head);
            }
            value
        }
    }
}

// ---------------------------------------------------------------------------
// Specificity (SAC-M12): one agent's view of the section
// ---------------------------------------------------------------------------

/// Calls `$m!(<shared key>, <field path>)` for every key whose layers resolve
/// to one value (the highest layer's, or the monotonic rule's), the keys a
/// per-agent form replaces for its agent.
macro_rules! for_each_scalar {
    ($m:ident) => {
        $m!("telemetry", telemetry);
        $m!("auto-memory", auto_memory);
        $m!("commit-attribution", commit_attribution);
        $m!("checkpointing", checkpointing);
        $m!("compaction.auto", compaction_auto);
        $m!("compaction.threshold", compaction_threshold);
        $m!("context-window", context_window);
        $m!("max-turns", max_turns);
        $m!("headless-timeout", headless_timeout);
        $m!("session-retention-days", session_retention_days);
        $m!("prompt-history", prompt_history);
        $m!("session-titles", session_titles);
        $m!("ask-user", ask_user);
        $m!("output-style", output_style);
        $m!("disabled-tools", disabled_tools);
        $m!("subagent-delegation", subagent_delegation);
        $m!("web-search", web_search);
        $m!("web-fetch", web_fetch);
        $m!("shell", shell);
        $m!("shell-timeout-secs", shell_timeout_secs);
        $m!("dangerous-command-guard", dangerous_command_guard);
        $m!("context.respect-gitignore", context.respect_gitignore);
        $m!("context.read-other-agents", context.read_other_agents);
        $m!("ui.theme", ui.theme);
        $m!("ui.notifications", ui.notifications);
        $m!("ui.status-line", ui.status_line);
        $m!("ui.vim-mode", ui.vim_mode);
        $m!("ui.editor", ui.editor);
        $m!("ui.screen", ui.screen);
        $m!("ui.show-thinking", ui.show_thinking);
        $m!("ui.transcript-detail", ui.transcript_detail);
        $m!("ui.show-costs", ui.show_costs);
        $m!("ui.tips", ui.tips);
        $m!("permissions.approval-mode", permissions.approval_mode);
        $m!("tool-environment.inherit", tool_environment.inherit);
        $m!("tool-environment.exclude", tool_environment.exclude);
        $m!("agent-sandbox.enabled", agent_sandbox.enabled);
        $m!("agent-sandbox.filesystem", agent_sandbox.filesystem);
        $m!("agent-sandbox.network", agent_sandbox.network);
        $m!(
            "agent-sandbox.auto-allow-shell",
            agent_sandbox.auto_allow_shell
        );
        $m!("lsp.enabled", lsp.enabled);
    };
}

/// Calls `$m!(<shared key>, <field path>)` for every list whose layers merge
/// as a union: a per-agent form adds its entries for its agent and drops
/// none of the shared ones, so a narrowing (`deny`, `denied-paths`) set for
/// every agent cannot be lifted for one by a more specific form.
macro_rules! for_each_union {
    ($m:ident) => {
        $m!("permissions.allow", permissions.allow);
        $m!("permissions.ask", permissions.ask);
        $m!("permissions.deny", permissions.deny);
        $m!("context.ignore", context.ignore);
        $m!("additional-directories", additional_directories);
        $m!("agent-sandbox.writable-paths", agent_sandbox.writable_paths);
        $m!("agent-sandbox.denied-paths", agent_sandbox.denied_paths);
        $m!(
            "agent-sandbox.allowed-domains",
            agent_sandbox.allowed_domains
        );
        $m!("agent-sandbox.denied-domains", agent_sandbox.denied_domains);
    };
}

/// The JSON text of a value, for the report and `--explain`.
fn value_text<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

impl AgentConfigResolution {
    /// The section as `agent` (its canonical configuration name,
    /// `Agent-Specific.md` § Agent names) receives it: every
    /// key its per-agent forms set replaces the shared value for it
    /// (`README.md` § Per-agent forms and precedence, step 2: "a more
    /// specific value set in any layer beats a less specific one set in a
    /// higher layer"), each recorded in [`Self::forms_applied`]. A list
    /// merged as a union gains the per-agent entries; `strict` turned off by
    /// a repository or workspace layer's per-agent form while the shared
    /// form has it on stays on, as within one form. The other agents' tables
    /// are kept (their values are reported `ignored` for this launch).
    pub fn for_agent(&self, agent: &str) -> AgentConfigResolution {
        let mut out = self.clone();
        let Some(forms) = self.agents.get(agent).and_then(|settings| settings.forms.as_deref())
        else {
            return out;
        };
        let per_agent = |key: &str| format!("{AGENT_CONFIG_SECTION}.agents.{agent}.{key}");
        macro_rules! scalar {
            ($key:literal, $($field:ident).+) => {
                if let Some(form) = &forms.$($field).+ {
                    let shadowed = out.$($field).+.as_ref().map(|shared| {
                        (value_text(&shared.value), shared.layer.clone())
                    });
                    out.forms_applied.push(FormNote {
                        key: format!("{AGENT_CONFIG_SECTION}.{}", $key),
                        per_agent_key: per_agent($key),
                        layer: form.layer.clone(),
                        shadowed,
                    });
                    out.$($field).+ = Some(form.clone());
                }
            };
        }
        for_each_scalar!(scalar);
        macro_rules! union {
            ($key:literal, $($field:ident).+) => {
                for entry in &forms.$($field).+ {
                    if !out.$($field).+.iter().any(|shared| shared.value == entry.value) {
                        out.forms_applied.push(FormNote {
                            key: format!("{AGENT_CONFIG_SECTION}.{}", $key),
                            per_agent_key: per_agent($key),
                            layer: entry.layer.clone(),
                            shadowed: None,
                        });
                        out.$($field).+.push(entry.clone());
                    }
                }
            };
        }
        for_each_union!(union);
        for (name, value) in &forms.env {
            let shadowed = out
                .env
                .get(name)
                .map(|shared| ("(value not shown)".to_string(), shared.layer.clone()));
            out.forms_applied.push(FormNote {
                key: format!("{AGENT_CONFIG_SECTION}.env.{name}"),
                per_agent_key: per_agent(&format!("env.{name}")),
                layer: value.layer.clone(),
                shadowed,
            });
            out.env.insert(name.clone(), value.clone());
        }
        // `strict` only narrows across forms too.
        for (key, form, shared) in [
            (
                "permissions.strict",
                &forms.permissions.strict,
                &mut out.permissions.strict,
            ),
            (
                "agent-sandbox.strict",
                &forms.agent_sandbox.strict,
                &mut out.agent_sandbox.strict,
            ),
        ] {
            let Some(form) = form else { continue };
            let shared_on = shared.as_ref().is_some_and(|shared| shared.value);
            if !form.value && shared_on && form.layer.is_untrusted() {
                out.ignored.push(IgnoredValue {
                    key: per_agent(key),
                    layer: form.layer.clone(),
                    reason: "a repository or workspace layer may turn `strict` on, not off"
                        .to_string(),
                });
                continue;
            }
            let shadowed = shared.as_ref().map(|s| (value_text(&s.value), s.layer.clone()));
            out.forms_applied.push(FormNote {
                key: format!("{AGENT_CONFIG_SECTION}.{key}"),
                per_agent_key: per_agent(key),
                layer: form.layer.clone(),
                shadowed,
            });
            *shared = Some(form.clone());
        }
        out
    }

    /// The `--explain` lines of the per-agent forms of the shared key `rest`
    /// (relative to `agent-config.`): for each agent whose per-agent form
    /// sets it, the value and its layer, and the shared value it shadows
    /// there.
    fn explain_per_agent_forms(&self, rest: &str, out: &mut String) {
        use fmt::Write as _;
        for (agent, settings) in &self.agents {
            let Some(forms) = settings.forms.as_deref() else {
                continue;
            };
            let projected = self.for_agent(agent);
            for note in projected.forms_applied.iter().filter(|note| {
                covers(&format!("{AGENT_CONFIG_SECTION}.{rest}"), &note.key) || (rest.is_empty())
            }) {
                let shared = note.key.trim_start_matches("agent-config.");
                match &note.shadowed {
                    Some((value, layer)) => {
                        let _ = writeln!(
                            out,
                            "{}: shared value {value} from the {layer} is shadowed for {agent} by \
                             {} = {} from the {}",
                            note.key,
                            note.per_agent_key,
                            forms.scalar_text(shared).unwrap_or_else(|| "(list entry)".into()),
                            note.layer
                        );
                    }
                    None => {
                        let _ = writeln!(
                            out,
                            "{}: for {agent}, {} = {} from the {}",
                            note.key,
                            note.per_agent_key,
                            forms.scalar_text(shared).unwrap_or_else(|| "(added entries)".into()),
                            note.layer
                        );
                    }
                }
            }
        }
    }

    /// The JSON text of the scalar key `key` (relative to `agent-config.`),
    /// if it is one and is set.
    fn scalar_text(&self, key: &str) -> Option<String> {
        let mut found = None;
        macro_rules! text {
            ($key:literal, $($field:ident).+) => {
                if key == $key {
                    found = self.$($field).+.as_ref().map(|value| value_text(&value.value));
                }
            };
        }
        for_each_scalar!(text);
        if key == "permissions.strict" {
            found = self.permissions.strict.as_ref().map(|v| v.value.to_string());
        }
        if key == "agent-sandbox.strict" {
            found = self.agent_sandbox.strict.as_ref().map(|v| v.value.to_string());
        }
        found
    }

    /// The layer of the scalar key `key`, if it is one and is set.
    fn scalar_layer(&self, key: &str) -> Option<LayerRef> {
        let mut found = None;
        macro_rules! layer {
            ($key:literal, $($field:ident).+) => {
                if key == $key {
                    found = self.$($field).+.as_ref().map(|value| value.layer.clone());
                }
            };
        }
        for_each_scalar!(layer);
        found
    }

    /// The `--explain` text of `agent-config.agents[.<agent>[.<key>]]`.
    fn explain_agents(&self, rest: Option<&str>, out: &mut String) {
        use fmt::Write as _;
        let (agent_filter, key_filter) = match rest {
            None => (None, None),
            Some(rest) => match rest.split_once('.') {
                Some((agent, key)) => (Some(agent), Some(key)),
                None => (Some(rest), None),
            },
        };
        let agent_filter =
            agent_filter.map(|agent| super::agents::canonical_agent(agent).unwrap_or(agent));
        let wants = |key: &str| {
            key_filter.is_none_or(|filter| {
                key == filter
                    || key.starts_with(&format!("{filter}."))
                    || filter.starts_with(&format!("{key}."))
            })
        };
        for (agent, settings) in &self.agents {
            if agent_filter.is_some_and(|filter| filter != agent) {
                continue;
            }
            let base = format!("{AGENT_CONFIG_SECTION}.agents.{agent}");
            for (key, value) in [
                (
                    "model",
                    settings.model.as_ref().map(|v| (value_text(&v.value), &v.layer)),
                ),
                (
                    "fallback-models",
                    settings.fallback_models.as_ref().map(|v| (value_text(&v.value), &v.layer)),
                ),
                (
                    "secondary-model",
                    settings.secondary_model.as_ref().map(|v| (value_text(&v.value), &v.layer)),
                ),
                (
                    "effort",
                    settings.effort.as_ref().map(|v| (value_text(&v.value), &v.layer)),
                ),
            ] {
                if let Some((value, layer)) = value.filter(|_| wants(key)) {
                    let _ = writeln!(out, "{base}.{key} = {value}: from the {layer}");
                }
            }
            for (key, value) in &settings.specific {
                if wants(key) {
                    let _ = writeln!(
                        out,
                        "{base}.{key} = {}: from the {}",
                        value_text(&value.value),
                        value.layer
                    );
                }
            }
            for (target, leaves) in &settings.native {
                for leaf in leaves {
                    let key = format!("{target}.{}", leaf.dotted());
                    if wants(&key) {
                        let _ = writeln!(
                            out,
                            "{base}.{key} = {}: from the {} (native leaf)",
                            value_text(&leaf.value),
                            leaf.layer
                        );
                    }
                }
            }
            if let Some(forms) = settings.forms.as_deref() {
                let mut keys = Vec::new();
                macro_rules! collect {
                    ($key:literal, $($field:ident).+) => {
                        if forms.$($field).+.is_some() {
                            keys.push($key);
                        }
                    };
                }
                for_each_scalar!(collect);
                for key in keys.into_iter().filter(|key| wants(key)) {
                    let layer = forms.scalar_layer(key).map(|l| l.to_string()).unwrap_or_default();
                    let shadowed = match self.scalar_text(key) {
                        Some(shared) => format!(
                            "; shadows the shared value {shared} from the {}",
                            self.scalar_layer(key).map(|l| l.to_string()).unwrap_or_default()
                        ),
                        None => String::new(),
                    };
                    let _ = writeln!(
                        out,
                        "{base}.{key} = {}: from the {layer} (per-agent form){shadowed}",
                        forms.scalar_text(key).unwrap_or_default()
                    );
                }
            }
        }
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
    OutputStyles,
    LspServers,
}

impl Kind {
    const fn table(self) -> &'static str {
        match self {
            Self::Commands => "commands",
            Self::Rules => "rules",
            Self::Skills => "skills",
            Self::McpServers => "mcp-servers",
            Self::Subagents => "subagents",
            Self::OutputStyles => "output-styles",
            Self::LspServers => "lsp.servers",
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
slot_table!(OutputStyleEntry, output_styles);
slot_table!(LspServerEntry, lsp_servers);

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
        resolver.slots(kind).entry(name).or_default().set_toggle(enabled, layer);
        return;
    }
    if let Some((key, item, text)) = critical_of(&name, &entry) {
        if !resolver.gate(key, item, text, layer) {
            return;
        }
    }
    resolver.slots(kind).entry(name).or_default().define(entry, layer);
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
    hook_value(id, entry, None)
}

/// Switching off a hook the trusted layers put in effect is security-critical
/// too: it takes a trusted layer's hook away, and a hook on a blocking event
/// is a guard (`Hooks.md` § Neutral events: its `deny` blocks the call). Its
/// key is the hook's; its consent text is the trusted layers' definition it
/// removes, with `enabled = false`. A definition's own text has no `enabled`
/// ([`hook_critical`]), so consent to run a hook, or a copy of it, never
/// answers whether to remove it, and a changed definition is a new question.
fn hook_removal_critical(id: &str, removed: &HookEntry) -> Critical {
    hook_value(id, removed, Some(false))
}

/// The security-critical value of hook `id`: `entry` with that `id` and with
/// `enabled`, as canonical JSON.
fn hook_value(id: &str, entry: &HookEntry, enabled: Option<bool>) -> Critical {
    (
        SecurityCriticalKey::AgentConfigHooks,
        format!("{AGENT_CONFIG_SECTION}.hooks.{id}"),
        canonical(&HookEntry {
            id: Some(id.to_string()),
            enabled,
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

/// A language server is a command the agent runs: every definition is
/// security-critical, with the whole definition as the consent text
/// (`LSP.md` § Keys), so a changed argument or variable is a new question.
fn lsp_critical(name: &str, entry: &LspServerEntry) -> Option<Critical> {
    Some((
        SecurityCriticalKey::AgentConfigLspServers,
        format!("{AGENT_CONFIG_SECTION}.lsp.servers.{name}"),
        canonical(&entry.without_enabled()),
    ))
}

/// Set `slot` to `value` from `layer` when the layer sets it.
fn set<T>(slot: &mut Option<Sourced<T>>, value: Option<T>, layer: &LayerRef) {
    if let Some(value) = value {
        *slot = Some(Sourced {
            value,
            layer: layer.clone(),
        });
    }
}

/// The promoted keys of one layer's section (SAC-M11), taken out of it so
/// [`Resolver::apply_promoted`] reads them in one place.
struct Promoted {
    checkpointing: Option<bool>,
    compaction: super::schema::CompactionEntry,
    context_window: Option<u64>,
    max_turns: Option<u32>,
    headless_timeout: Option<String>,
    session_retention_days: Option<u32>,
    prompt_history: Option<bool>,
    session_titles: Option<bool>,
    ask_user: Option<bool>,
    output_style: Option<String>,
    output_styles: BTreeMap<String, OutputStyleEntry>,
    disabled_tools: Option<Vec<String>>,
    subagent_delegation: Option<bool>,
    web_search: Option<bool>,
    web_fetch: Option<bool>,
    shell: Option<String>,
    shell_timeout_secs: Option<u32>,
    tool_environment: super::schema::ToolEnvironmentEntry,
    additional_directories: Option<Vec<String>>,
    dangerous_command_guard: Option<bool>,
    agent_sandbox: AgentSandboxEntry,
    lsp_enabled: Option<bool>,
    lsp_servers: BTreeMap<String, LspServerEntry>,
}

impl Promoted {
    fn take(section: &mut AgentConfigSection) -> Self {
        let lsp = std::mem::take(&mut section.lsp);
        Self {
            checkpointing: section.checkpointing.take(),
            compaction: std::mem::take(&mut section.compaction),
            context_window: section.context_window.take(),
            max_turns: section.max_turns.take(),
            headless_timeout: section.headless_timeout.take(),
            session_retention_days: section.session_retention_days.take(),
            prompt_history: section.prompt_history.take(),
            session_titles: section.session_titles.take(),
            ask_user: section.ask_user.take(),
            output_style: section.output_style.take(),
            output_styles: std::mem::take(&mut section.output_styles),
            disabled_tools: section.disabled_tools.take(),
            subagent_delegation: section.subagent_delegation.take(),
            web_search: section.web_search.take(),
            web_fetch: section.web_fetch.take(),
            shell: section.shell.take(),
            shell_timeout_secs: section.shell_timeout_secs.take(),
            tool_environment: std::mem::take(&mut section.tool_environment),
            additional_directories: section.additional_directories.take(),
            dangerous_command_guard: section.dangerous_command_guard.take(),
            agent_sandbox: std::mem::take(&mut section.agent_sandbox),
            lsp_enabled: lsp.enabled,
            lsp_servers: lsp.servers,
        }
    }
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
                    // Every other key that resolves to one value (SAC-M12).
                    _ => self
                        .scalar_text(rest)
                        .zip(self.scalar_layer(rest))
                        .map(|(value, layer)| format!("{key} = {value}: from the {layer}\n")),
                };
                if let Some(text) = text {
                    out.push_str(&text);
                }
            }
        }
        // The per-agent forms that shadow or extend this key for one agent
        // (`README.md` § Per-agent forms and precedence), and the agents'
        // own tables.
        if table == "agents" {
            self.explain_agents(name, &mut out);
        } else if !rest.is_empty() {
            self.explain_per_agent_forms(rest, &mut out);
        }
        for deprecated in self.deprecated.iter().filter(|d| {
            rest.is_empty()
                || covers(key, &d.key)
                || covers(key, &d.replacement)
                || covers(&d.key, key)
        }) {
            let _ = writeln!(
                out,
                "{} (from the {}): {}",
                deprecated.key,
                deprecated.layer,
                deprecated.describe()
            );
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
    /// toggle over a non-critical item (a rule, above) still applies at once,
    /// and so does a `false` toggle over an MCP server or a command
    /// (narrowing); a `false` toggle over a hook a trusted layer defined does
    /// not (`a_repository_toggle_removing_a_trusted_hook_needs_consent`).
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

    /// `(key, removed by, defined by)` of each removed item, by scope tag.
    fn removals(config: &AgentConfigResolution) -> Vec<(&str, &str, Option<&str>)> {
        config
            .removed
            .iter()
            .map(|removed| {
                (
                    removed.key.as_str(),
                    removed.removed_by.scope.tag.as_str(),
                    removed.defined_by.as_ref().map(|layer| layer.scope.tag.as_str()),
                )
            })
            .collect()
    }

    /// `(key, scope)` of each consent question.
    fn questions(queries: &[ConsentQuery]) -> Vec<(&str, &str)> {
        queries.iter().map(|query| (query.key.as_str(), query.scope.as_str())).collect()
    }

    /// The consent text of switching hook `id` off: the definition it
    /// removes, with that `id` and `enabled = false`, as canonical JSON.
    fn switched_off(id: &str, definition: &HookEntry) -> String {
        canonical(&HookEntry {
            id: Some(id.to_string()),
            enabled: Some(false),
            ..definition.clone()
        })
    }

    /// A `pre-tool-use` hook: its `deny` (exit 2) blocks the tool call.
    const GUARD: &str = "[[agent-config.hooks]]\nid = \"guard\"\nevent = \"pre-tool-use\"\n\
                         command = \"exit 2\"\n";
    /// A toggle that removes `guard`.
    const GUARD_OFF: &str = "[[agent-config.hooks]]\nid = \"guard\"\nenabled = false\n";
    /// A `stop` hook under the guard's `id`: it replaces the guard and guards
    /// nothing.
    const GUARD_STAND_IN: &str = "[[agent-config.hooks]]\nid = \"guard\"\nevent = \"stop\"\n\
                                  command = \"true\"\n";

    /// Regression (agent-harbor
    /// `issues/2026-12-10-a-repository-layer-can-switch-off-a-trusted-layers-hook-with-enabled-false-without-consent.org`):
    /// a repository toggle `enabled = false` over a hook a trusted layer
    /// defined switched that layer's guard off without consent, with no line
    /// in any report but `--explain`'s removal. Removing it changes what a
    /// trusted layer put in effect, as a repository definition of the same
    /// `id` would, so it needs consent too: until then the hook stays and the
    /// toggle is withheld, named with its layer; consented, the removal
    /// applies.
    #[test]
    fn a_repository_toggle_removing_a_trusted_hook_needs_consent() {
        let layers = [user(GUARD), repo(GUARD_OFF)];
        let config = resolve(&layers);
        let hooks: Vec<_> = config
            .hooks
            .iter()
            .map(|hook| (hook.name.as_str(), hook.defined_by.scope.tag.as_str()))
            .collect();
        assert_eq!(
            hooks,
            [("guard", "user")],
            "the user's guard stays in effect: {:#?}",
            config.removed
        );
        assert!(config.hooks[0].toggled_by.is_none());
        assert!(config.removed.is_empty(), "{:#?}", config.removed);
        assert!(config.faults.is_empty(), "{:#?}", config.faults);
        assert!(config.ignored.is_empty(), "{:#?}", config.ignored);
        // The toggle is held back as a consent question naming the hook and
        // the repository layer, and reported withheld.
        let withheld: Vec<_> = config
            .withheld()
            .map(|value| {
                (
                    value.key,
                    value.item.as_str(),
                    value.layer.to_string(),
                    value.state.clone(),
                )
            })
            .collect();
        assert_eq!(
            withheld,
            [(
                SecurityCriticalKey::AgentConfigHooks,
                "agent-config.hooks.guard",
                "repo layer (repo.toml)".to_string(),
                SecurityState::NeedsConsent
            )]
        );
        let pending: Vec<ConsentQuery> = config.pending_consent().cloned().collect();
        assert_eq!(pending, config.consent_candidates, "the one question asked");
        assert_eq!(questions(&pending), [("agent-config.hooks.guard", "repo")]);
        let removal = pending[0].clone();
        assert_eq!(
            removal.text,
            switched_off("guard", &config.hooks[0].entry),
            "the user's guard, switched off"
        );
        let explain = config.explain("agent-config.hooks.guard").expect("agent-config key");
        assert!(
            explain.contains(
                "Agent-config hook `guard`: in effect\n  defined by: user layer (user.toml)\n"
            ),
            "{explain}"
        );
        assert!(
            explain.contains(
                "agent-config.hooks.guard from the repo layer (repo.toml): security-critical; \
                 consent: NOT GRANTED"
            ),
            "{explain}"
        );
        assert!(!explain.contains("removed by"), "{explain}");

        // The question is the removal of that definition, not the
        // definition: consent to run the same entry from the repository does
        // not answer it.
        let (_, _, definition) = hook_critical("guard", &config.hooks[0].entry);
        assert_ne!(removal.text, definition);
        let run_it = HashSet::from([ConsentQuery {
            text: definition,
            ..removal.clone()
        }]);
        let config = resolve_agent_config(&layers, SessionPolicy::UNRESTRICTED, &run_it);
        assert_eq!(
            config.hooks.len(),
            1,
            "consent to run the guard is not consent to remove it"
        );

        // Consented, the removal applies and names who removed what.
        let consented = HashSet::from([removal.clone()]);
        let config = resolve_agent_config(&layers, SessionPolicy::UNRESTRICTED, &consented);
        assert!(config.hooks.is_empty(), "{:#?}", config.hooks);
        assert_eq!(
            removals(&config),
            [("agent-config.hooks.guard", "repo", Some("user"))]
        );
        assert_eq!(config.withheld().count(), 0, "{:#?}", config.security);
        let explain = config.explain("agent-config.hooks.guard").expect("agent-config key");
        assert!(
            explain.contains(
                "agent-config.hooks.guard: removed by `enabled = false` in the repo layer \
                 (repo.toml) (defined by the user layer (user.toml))"
            ),
            "{explain}"
        );
        assert!(
            explain.contains(
                "agent-config.hooks.guard from the repo layer (repo.toml): security-critical; \
                 consent: GRANTED"
            ),
            "{explain}"
        );

        // The consent binds the definition it removes: a changed guard is a
        // new question, and stays until it is answered.
        let changed = [user(&GUARD.replace("exit 2", "exit 3")), repo(GUARD_OFF)];
        let config = resolve_agent_config(&changed, SessionPolicy::UNRESTRICTED, &consented);
        assert_eq!(config.hooks.len(), 1);
        let pending: Vec<_> = config.pending_consent().collect();
        assert_eq!(
            questions(&config.consent_candidates),
            [("agent-config.hooks.guard", "repo")]
        );
        assert_eq!(pending, [&config.consent_candidates[0]]);
        assert_eq!(
            pending[0].text,
            switched_off("guard", &config.hooks[0].entry)
        );
        assert_ne!(pending[0].text, removal.text);

        // Under a third-party grant the floor refuses it, and consent cannot
        // admit it.
        let config = resolve_agent_config(&layers, SessionPolicy::THIRD_PARTY, &consented);
        assert_eq!(config.hooks.len(), 1);
        let states: Vec<_> = config.withheld().map(|value| value.state.clone()).collect();
        assert_eq!(
            states,
            [SecurityState::RefusedByGrant {
                id: "third_party_repo_hook_forbidden"
            }]
        );
    }

    /// The bypass a repository copy opened (review of the fix above): a
    /// repository definition that replaces the user's guard with a copy of
    /// it asks to run the copy, a question that reads like the guard itself;
    /// once that was consented, a toggle `enabled = false` over the copy took
    /// the user's guard away with no question. Switching it off is the
    /// removal of the user's guard whichever entry stands in for it, so it
    /// asks that question, the same in both consent passes, from a later
    /// layer (`repo-user`) or from the copy's own file (a default `id`).
    #[test]
    fn a_repository_copy_of_a_trusted_hook_does_not_unlock_its_removal() {
        let user_guard = user(GUARD);
        let guard = resolve(std::slice::from_ref(&user_guard)).hooks[0].entry.clone();
        let layers = [
            user_guard,
            repo(GUARD),
            layer("repo-user", ConfigScopeTier::Untrusted, GUARD_OFF),
        ];
        let config = resolve(&layers);
        assert_eq!(
            questions(&config.consent_candidates),
            [
                ("agent-config.hooks.guard", "repo"),
                ("agent-config.hooks.guard", "repo-user")
            ]
        );
        let (copy, off) = (
            config.consent_candidates[0].clone(),
            config.consent_candidates[1].clone(),
        );
        assert_eq!(off.text, switched_off("guard", &guard));
        assert_eq!(config.hooks[0].defined_by.scope.tag, "user");

        // Only the copy consented: it stands in for the guard, and the toggle
        // is withheld on the question the first pass asked.
        let only_copy = HashSet::from([copy]);
        let config = resolve_agent_config(&layers, SessionPolicy::UNRESTRICTED, &only_copy);
        let hooks: Vec<_> = config
            .hooks
            .iter()
            .map(|hook| (hook.name.as_str(), hook.defined_by.scope.tag.as_str()))
            .collect();
        assert_eq!(hooks, [("guard", "repo")], "{:#?}", config.removed);
        assert!(config.removed.is_empty(), "{:#?}", config.removed);
        assert_eq!(config.pending_consent().collect::<Vec<_>>(), [&off]);

        // Both consented, the guard is switched off.
        let config = all_consented(&layers);
        assert!(config.hooks.is_empty(), "{:#?}", config.hooks);
        assert_eq!(
            removals(&config),
            [("agent-config.hooks.guard", "repo-user", Some("repo"))]
        );

        // In one file: a copy without an `id` takes the user's default id,
        // which a toggle in the same file names.
        let unnamed = "[[agent-config.hooks]]\nevent = \"pre-tool-use\"\ncommand = \"exit 2\"\n";
        let user_hook = user(unnamed);
        let id = resolve(std::slice::from_ref(&user_hook)).hooks[0].name.clone();
        assert!(id.starts_with("h-"), "{id}");
        let layers = [
            user_hook,
            repo(&format!(
                "{unnamed}[[agent-config.hooks]]\nid = \"{id}\"\nenabled = false\n"
            )),
        ];
        let config = resolve(&layers);
        assert!(config.faults.is_empty(), "{:#?}", config.faults);
        let key = format!("agent-config.hooks.{id}");
        assert_eq!(
            questions(&config.consent_candidates),
            [(key.as_str(), "repo"), (key.as_str(), "repo")]
        );
        let (copy, off) = (
            config.consent_candidates[0].clone(),
            config.consent_candidates[1].clone(),
        );
        assert!(off.text.contains(r#""enabled":false"#), "{}", off.text);
        let only_copy = HashSet::from([copy]);
        let config = resolve_agent_config(&layers, SessionPolicy::UNRESTRICTED, &only_copy);
        assert_eq!(config.hooks.len(), 1, "{:#?}", config.removed);
        assert_eq!(config.hooks[0].defined_by.scope.tag, "repo");
        assert_eq!(config.pending_consent().collect::<Vec<_>>(), [&off]);
        assert!(all_consented(&layers).hooks.is_empty());

        // A stand-in that is not a copy: the question still names the
        // user's guard, not the entry that replaced it.
        let layers = [
            user(GUARD),
            repo(GUARD_STAND_IN),
            layer("repo-user", ConfigScopeTier::Untrusted, GUARD_OFF),
        ];
        for config in [resolve(&layers), all_consented(&layers)] {
            let off = &config.consent_candidates[1];
            assert_eq!(
                (off.key.as_str(), off.scope.as_str()),
                ("agent-config.hooks.guard", "repo-user")
            );
            assert_eq!(off.text, switched_off("guard", &guard));
        }
        assert!(all_consented(&layers).hooks.is_empty());
    }

    /// A repository definition with `enabled = false` over a hook the user
    /// defined switches the user's hook off as a toggle would. It asked only
    /// to run its own entry, a question whose text leaves `enabled` out, so
    /// consent to run a copy of the guard switched the guard off. It asks
    /// both questions now, in one pass; a disabled definition with no
    /// trusted hook under it asks only the first.
    #[test]
    fn a_repository_definition_with_enabled_false_needs_consent_to_remove_a_trusted_hook() {
        let disabled_copy = format!("{GUARD}enabled = false\n");
        let layers = [user(GUARD), repo(&disabled_copy)];
        let config = resolve(&layers);
        assert_eq!(
            questions(&config.consent_candidates),
            [
                ("agent-config.hooks.guard", "repo"),
                ("agent-config.hooks.guard", "repo")
            ]
        );
        let (definition, off) = (
            config.consent_candidates[0].clone(),
            config.consent_candidates[1].clone(),
        );
        let guard = &config.hooks[0].entry;
        assert_eq!(definition.text, hook_critical("guard", guard).2);
        assert_eq!(off.text, switched_off("guard", guard));
        assert_eq!(config.hooks[0].defined_by.scope.tag, "user");
        assert!(config.removed.is_empty(), "{:#?}", config.removed);

        // Either answer alone leaves the guard in effect and the other one
        // pending.
        for (given, missing) in [(&definition, &off), (&off, &definition)] {
            let consent = HashSet::from([given.clone()]);
            let config = resolve_agent_config(&layers, SessionPolicy::UNRESTRICTED, &consent);
            assert_eq!(config.hooks.len(), 1, "{:#?}", config.removed);
            assert_eq!(config.hooks[0].defined_by.scope.tag, "user");
            assert_eq!(config.pending_consent().collect::<Vec<_>>(), [missing]);
        }
        let config = all_consented(&layers);
        assert!(config.hooks.is_empty(), "{:#?}", config.hooks);
        assert_eq!(
            removals(&config),
            [("agent-config.hooks.guard", "repo", Some("repo"))]
        );

        // With no trusted hook under it, only its own question.
        assert_eq!(
            resolve(&[repo(&disabled_copy)]).consent_candidates,
            [definition]
        );
    }

    /// Regression (review of this fix): once the repository's removal of the
    /// user's guard was asked, a higher layer turning the guard back on asked
    /// to run it only after that removal was consented, in the second consent
    /// pass, whose questions `ah-cli` never asks; so the guard stayed off and
    /// the question came back at every launch. The guard is the user's own
    /// and the user leaves it on, so turning it back on returns to what the
    /// user put in effect: it asks nothing, in either pass. A repository
    /// definition switched off still needs consent to be turned back on.
    #[test]
    fn turning_a_trusted_hook_back_on_after_a_repository_removal_asks_nothing() {
        let on = "[[agent-config.hooks]]\nid = \"guard\"\nenabled = true\n";
        let repo_user_on = layer("repo-user", ConfigScopeTier::Untrusted, on);
        let layers = [user(GUARD), repo(GUARD_OFF), repo_user_on.clone()];
        for config in [resolve(&layers), all_consented(&layers)] {
            let hooks: Vec<_> = config
                .hooks
                .iter()
                .map(|hook| {
                    (
                        hook.name.as_str(),
                        hook.defined_by.scope.tag.as_str(),
                        hook.toggled_by.as_ref().map(|layer| layer.scope.tag.as_str()),
                    )
                })
                .collect();
            assert_eq!(
                hooks,
                [("guard", "user", Some("repo-user"))],
                "{:#?}",
                config.removed
            );
            assert!(config.removed.is_empty(), "{:#?}", config.removed);
            assert_eq!(
                questions(&config.consent_candidates),
                [("agent-config.hooks.guard", "repo")]
            );
        }
        assert_eq!(all_consented(&layers).pending_consent().count(), 0);

        // The stand-in, defined switched off (both its questions consented),
        // is the repository's own entry: turning it on runs it, so it asks.
        let layers = [
            user(GUARD),
            repo(&format!("{GUARD_STAND_IN}enabled = false\n")),
            repo_user_on,
        ];
        let first: HashSet<ConsentQuery> =
            resolve(&layers).consent_candidates.into_iter().collect();
        assert_eq!(first.len(), 2);
        let config = resolve_agent_config(&layers, SessionPolicy::UNRESTRICTED, &first);
        assert!(config.hooks.is_empty(), "{:#?}", config.hooks);
        let pending: Vec<_> = config
            .pending_consent()
            .map(|query| (query.key.as_str(), query.scope.as_str()))
            .collect();
        assert_eq!(pending, [("agent-config.hooks.guard", "repo-user")]);
    }

    /// Who must ask to remove a hook: a repository or workspace layer
    /// removing a hook the trusted layers left in effect. The controls: the
    /// invoking user removes the system's hook freely, a repository layer
    /// removes the repository's own hook (one a repository layer defined)
    /// freely, a toggle that changes nothing asks nothing, and the trusted
    /// layers' latest word, not a repository restore, decides whether a hook
    /// is theirs in effect.
    #[test]
    fn only_a_repository_or_workspace_layer_removing_a_trusted_hook_asks() {
        let hook = |id: &str, event: &str| {
            format!(
                "[[agent-config.hooks]]\nid = \"{id}\"\nevent = \"{event}\"\ncommand = \"./{id}.sh\"\n"
            )
        };
        let off = |id: &str| format!("[[agent-config.hooks]]\nid = \"{id}\"\nenabled = false\n");
        // The layers in their precedence order (`config-core`'s `Scope`).
        let layers = [
            layer(
                "system",
                ConfigScopeTier::Configured,
                &[
                    hook("guard", "pre-tool-use"),
                    hook("audit", "post-tool-use"),
                    hook("scan", "user-prompt-submit"),
                ]
                .concat(),
            ),
            layer("workspace-file", ConfigScopeTier::Untrusted, &off("scan")),
            repo(&[hook("lint", "stop"), off("guard")].concat()),
            layer("repo-user", ConfigScopeTier::Untrusted, &off("lint")),
            layer("command-line", ConfigScopeTier::InvokingUser, &off("audit")),
        ];
        let asked = [
            ("agent-config.hooks.scan", "workspace-file"),
            ("agent-config.hooks.lint", "repo"),
            ("agent-config.hooks.guard", "repo"),
        ];
        let config = resolve(&layers);
        assert_eq!(questions(&config.consent_candidates), asked);
        let ids: Vec<_> = config.hooks.iter().map(|hook| hook.name.as_str()).collect();
        assert_eq!(ids, ["guard", "scan"], "until consented");
        assert_eq!(
            removals(&config),
            [
                ("agent-config.hooks.audit", "command-line", Some("system")),
                ("agent-config.hooks.lint", "repo-user", None),
            ]
        );

        // Everything consented: each removal applies, and the repository's
        // own hook, now in effect, is removed without a further question.
        let config = all_consented(&layers);
        assert!(config.hooks.is_empty(), "{:#?}", config.hooks);
        assert_eq!(
            removals(&config),
            [
                ("agent-config.hooks.guard", "repo", Some("system")),
                ("agent-config.hooks.audit", "command-line", Some("system")),
                ("agent-config.hooks.scan", "workspace-file", Some("system")),
                ("agent-config.hooks.lint", "repo-user", Some("repo")),
            ]
        );
        assert_eq!(questions(&config.consent_candidates), asked);
        assert_eq!(config.pending_consent().count(), 0);

        // A toggle over a hook a trusted layer already removed, or over no
        // hook at all, changes nothing and asks nothing.
        for layers in [
            vec![
                layer("system", ConfigScopeTier::Configured, GUARD),
                user(GUARD_OFF),
                repo(GUARD_OFF),
            ],
            vec![repo(GUARD_OFF)],
        ] {
            let config = resolve(&layers);
            assert!(config.hooks.is_empty(), "{:#?}", config.hooks);
            assert!(
                config.consent_candidates.is_empty(),
                "{:#?}",
                config.consent_candidates
            );
        }

        // The user left the system's guard off: a repository restore of it
        // asks, and once it is consented, a later toggle that switches the
        // guard off again takes nothing from a trusted layer and asks
        // nothing, in either pass.
        let on = "[[agent-config.hooks]]\nid = \"guard\"\nenabled = true\n";
        let system = layer("system", ConfigScopeTier::Configured, GUARD);
        let layers = [
            system.clone(),
            user(GUARD_OFF),
            repo(on),
            layer("repo-user", ConfigScopeTier::Untrusted, GUARD_OFF),
        ];
        let repo_asks = [("agent-config.hooks.guard", "repo")];
        assert_eq!(questions(&resolve(&layers).consent_candidates), repo_asks);
        let config = all_consented(&layers);
        assert!(config.hooks.is_empty(), "{:#?}", config.hooks);
        assert_eq!(
            removals(&config),
            [("agent-config.hooks.guard", "repo-user", Some("system"))]
        );
        assert_eq!(
            config.pending_consent().count(),
            0,
            "{:#?}",
            config.security
        );

        // A trusted layer that turns the guard back on puts it in effect
        // again, so the repository's toggle asks.
        let layers = [
            system,
            layer("db-org", ConfigScopeTier::Configured, GUARD_OFF),
            user(on),
            repo(GUARD_OFF),
        ];
        let config = resolve(&layers);
        assert_eq!(questions(&config.consent_candidates), repo_asks);
        assert_eq!(config.hooks.len(), 1, "{:#?}", config.removed);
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
