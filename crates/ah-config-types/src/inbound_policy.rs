// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `[[inbound_policy]]`: inbound agent policies in the configuration, and the
//! shape of a policy's session template (`specs/Inbound-Agent-Policies.md`
//! § "The policy object", § "Data Model" and § "The template's fields";
//! milestone Inbound-Agent-Policies M0).
//!
//! ```toml
//! [[inbound_policy]]
//! name = "support-email"
//! priority = 10
//! match = { channel_type = "email", binding_state = "unbound" }
//! template = { workspace = "none", sandbox_profile = "vm", delivery_rights = "reply_only" }
//! ```
//!
//! A policy maps an inbound message's provenance (its `match`, each dimension
//! a wildcard when left out) to the posture of the session it may start (its
//! `template`). Every template field is optional: one left out takes the
//! `quarantine` policy's value, so an incomplete template is never weaker than
//! quarantine. That resolution needs the organization's policies and is not
//! this module's; this module is the shape, and [`validate_template`] the
//! check every writer of a template runs (the configuration load, the hub's
//! policy store). Its published form is
//! `specs/Schemas/inbound-agent-policy-template.schema.json`.
//!
//! The file needs only `std`, `serde`, `serde_json` and `schemars`, so
//! `config-core`'s build script includes it by path and generates the
//! configuration schema from these types.

use serde::{Deserialize, Serialize};

/// The workspace value of a conversation-only session, with no project mount.
pub const NO_WORKSPACE: &str = "none";

/// The workspace value of the workspace the conversation is bound to (for
/// voice, the one the voice app's execution profile names); with none bound
/// it resolves as [`NO_WORKSPACE`].
pub const BOUND_WORKSPACE: &str = "bound";

/// The value that takes the workspace's own setting for a launch parameter,
/// so the policy is never wider than the workspace allows.
pub const WORKSPACE_DEFAULT: &str = "workspace_default";

/// The sandbox profile an inbound-triggered session may never run under.
pub const REFUSED_SANDBOX_PROFILE: &str = "disabled";

/// The strongest sandbox profile, which may replace any other when a
/// protected built-in is strengthened.
pub const STRONGEST_SANDBOX_PROFILE: &str = "vm";

/// The sandbox ladder, strongest first (§ "The built-ins' values",
/// "Strengthening"). A profile not on it, a named confinement profile,
/// equals only itself.
pub const SANDBOX_LADDER: [&str; 3] = ["vm", "devcontainer", "local"];

/// The channel type of voice events; `"install_grant"` is valid only in a
/// policy that matches it.
pub const VOICE_CHANNEL: &str = "voice";

/// `[[inbound_policy]]`: one policy.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InboundPolicyEntry {
    /// The policy's name, unique within the organization.
    pub name: String,
    /// The tiebreaker between equally specific matches; higher wins.
    #[serde(default)]
    pub priority: i64,
    /// The match dimensions; each left out is a wildcard.
    #[serde(default, rename = "match")]
    pub matching: InboundPolicyMatch,
    /// The session template.
    #[serde(default)]
    pub template: InboundPolicyTemplate,
}

/// A policy's match dimensions (§ "The policy object"); `None` is a wildcard.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InboundPolicyMatch {
    /// The adapter class (`email`, `slack`, `telegram`, `github`, `voice`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_type: Option<String>,
    /// A specific `chat_org_installs` row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_id: Option<i64>,
    /// `private`, `room` or `project_feed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_kind: Option<ConversationKind>,
    /// `bound_user`, `bound_room` or `unbound`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding_state: Option<BindingState>,
    /// The sender's highest matching org-context request category, or `none`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_tier: Option<String>,
    /// `new_task`, `follow_up`, `feedback_answer` or `conversation`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_kind: Option<MessageKind>,
    /// Voice only: `explicit` or `ambient`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_mode: Option<InputMode>,
    /// Voice only: `verified:<speaker>` or `unverified`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker_state: Option<String>,
    /// Voice only: a paired voice endpoint's id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
}

/// `conversation_kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConversationKind {
    Private,
    Room,
    ProjectFeed,
}

/// `binding_state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BindingState {
    BoundUser,
    BoundRoom,
    Unbound,
}

/// `message_kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    NewTask,
    FollowUp,
    FeedbackAnswer,
    Conversation,
}

/// `input_mode` (voice only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InputMode {
    Explicit,
    Ambient,
}

/// A policy's session template (§ "The template's fields"). Every field is
/// optional; one left out takes the `quarantine` policy's value.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InboundPolicyTemplate {
    /// A workspace id, `"none"` (a conversation-only session) or `"bound"`
    /// (the workspace the conversation is bound to).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// How the session may use the workspace; left out, read-only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_access: Option<WorkspaceAccess>,
    /// A starting point's name, or `"workspace_default"`; refused with
    /// `workspace: "none"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starting_point: Option<String>,
    /// A sandbox profile's name, or `"workspace_default"`; `"disabled"` is
    /// refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_profile: Option<String>,
    /// The executor pool and tags the session may run on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor_selector: Option<OrWorkspaceDefault<ExecutorSelector>>,
    /// The session's network allowlist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress_policy: Option<OrWorkspaceDefault<EgressPolicy>>,
    /// The credential-store entries the session may be given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_scope: Option<CredentialScope>,
    /// The `--auto-answer` categories permitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consent_boundary: Option<Vec<String>>,
    /// How far the session's output may reach.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_rights: Option<DeliveryRights>,
    /// The session's limits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caps: Option<Caps>,
    /// Whether the Manager Agent triages the message first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manager_involvement: Option<ManagerInvolvement>,
}

/// `workspace_access`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceAccess {
    ReadOnly,
    ReadWrite,
}

/// The keyword `"workspace_default"`, as a value of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub enum WorkspaceDefaultKeyword {
    #[serde(rename = "workspace_default")]
    WorkspaceDefault,
}

/// A field that is either its own value or `"workspace_default"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum OrWorkspaceDefault<T> {
    WorkspaceDefault(WorkspaceDefaultKeyword),
    Value(T),
}

/// `credential_scope`'s keywords.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CredentialKeyword {
    /// The workspace's own credential setting.
    WorkspaceDefault,
    /// Voice only: the entries the voice app's install grant lists.
    InstallGrant,
}

/// `credential_scope`: entry names, or a keyword.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum CredentialScope {
    Keyword(CredentialKeyword),
    Names(Vec<String>),
}

/// `executor_selector`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExecutorSelector {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
}

/// `egress_policy`. Left out, `model_provider` is `true` and `hosts` empty:
/// the model provider only.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EgressPolicy {
    /// Whether the session may reach its model provider (through its LLM proxy).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_provider: Option<bool>,
    /// Other hosts it may reach: `host.example` or `*.example`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hosts: Option<Vec<String>>,
}

/// `delivery_rights`: a monotonic ladder, lowest first.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryRights {
    /// Respond in the channel.
    ReplyOnly,
    /// Post summaries and links.
    Report,
    /// Push branches and open pull requests.
    Push,
    /// Merge.
    Merge,
}

/// `manager_involvement`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ManagerInvolvement {
    /// The Manager Agent triages the message first.
    Triage,
    /// The session launches directly.
    Direct,
}

/// `caps`: each optional.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Caps {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_wall_clock_minutes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_per_source: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_budget_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_ahr_mb: Option<u64>,
}

/// Why a template was refused, naming the field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateRefusal {
    /// The field, as a dotted path (`caps.max_budget_usd`); empty for the
    /// template as a whole.
    pub field: String,
    pub reason: String,
}

impl std::fmt::Display for TemplateRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.field.is_empty() {
            write!(f, "{}", self.reason)
        } else {
            write!(f, "{}: {}", self.field, self.reason)
        }
    }
}

impl std::error::Error for TemplateRefusal {}

fn refuse(field: &str, reason: impl Into<String>) -> TemplateRefusal {
    TemplateRefusal {
        field: field.to_string(),
        reason: reason.into(),
    }
}

/// Parse and check a template written as JSON (the hub's form). Any value
/// outside its field's shape, or an unknown field, refuses it.
///
/// # Errors
///
/// The refusal, naming the field.
pub fn parse_template(value: &serde_json::Value) -> Result<InboundPolicyTemplate, TemplateRefusal> {
    // serde's derived struct deserializer also accepts a JSON array, read
    // positionally (`["workspace"]` would set the first field), so the
    // object shape is checked before serde sees the value.
    if !value.is_object() {
        return Err(refuse("", "a template is an object"));
    }
    let template: InboundPolicyTemplate = serde_json::from_value(value.clone())
        .map_err(|error| shape_refusal(value, &error.to_string()))?;
    validate_template(&template)?;
    Ok(template)
}

/// Name the top-level field a serde error is about: the first whose value,
/// parsed alone, fails (an unknown top-level field fails as itself; an
/// unknown key inside `caps` fails as `caps`).
fn shape_refusal(value: &serde_json::Value, message: &str) -> TemplateRefusal {
    if let Some(object) = value.as_object() {
        for (key, field_value) in object {
            let mut single = serde_json::Map::new();
            single.insert(key.clone(), field_value.clone());
            if let Err(error) =
                serde_json::from_value::<InboundPolicyTemplate>(serde_json::Value::Object(single))
            {
                return refuse(key, error.to_string());
            }
        }
    } else {
        return refuse("", "a template is an object");
    }
    refuse("", message)
}

/// Check what serde's shapes cannot say (§ "The template's fields").
///
/// # Errors
///
/// The first refusal, naming its field.
pub fn validate_template(template: &InboundPolicyTemplate) -> Result<(), TemplateRefusal> {
    if let Some(workspace) = &template.workspace {
        non_empty("workspace", workspace)?;
        if workspace == NO_WORKSPACE && template.starting_point.is_some() {
            return Err(refuse(
                "starting_point",
                "a starting point needs a workspace; `workspace` is \"none\"",
            ));
        }
    }
    if let Some(starting_point) = &template.starting_point {
        non_empty("starting_point", starting_point)?;
    }
    if let Some(profile) = &template.sandbox_profile {
        non_empty("sandbox_profile", profile)?;
        if profile == REFUSED_SANDBOX_PROFILE {
            return Err(refuse(
                "sandbox_profile",
                "\"disabled\" is refused for inbound-triggered sessions",
            ));
        }
    }
    if let Some(OrWorkspaceDefault::Value(selector)) = &template.executor_selector {
        if let Some(pool) = &selector.pool {
            non_empty("executor_selector.pool", pool)?;
        }
        names("executor_selector.tags", selector.tags.as_deref())?;
    }
    if let Some(OrWorkspaceDefault::Value(egress)) = &template.egress_policy {
        for host in egress.hosts.iter().flatten() {
            if !is_host_pattern(host) {
                return Err(refuse(
                    "egress_policy.hosts",
                    format!("{host:?} is not a host or *.domain"),
                ));
            }
        }
    }
    if let Some(CredentialScope::Names(entries)) = &template.credential_scope {
        names("credential_scope", Some(entries))?;
    }
    names("consent_boundary", template.consent_boundary.as_deref())?;
    if let Some(caps) = &template.caps {
        for (field, value) in [
            ("caps.max_wall_clock_minutes", caps.max_wall_clock_minutes),
            (
                "caps.max_concurrent_per_source",
                caps.max_concurrent_per_source,
            ),
            ("caps.max_ahr_mb", caps.max_ahr_mb),
        ] {
            if value == Some(0) {
                return Err(refuse(field, "a cap is at least 1"));
            }
        }
        if let Some(budget) = caps.max_budget_usd {
            if !(budget.is_finite() && budget > 0.0) {
                return Err(refuse(
                    "caps.max_budget_usd",
                    "a budget is a positive number",
                ));
            }
        }
    }
    Ok(())
}

fn non_empty(field: &str, value: &str) -> Result<(), TemplateRefusal> {
    if value.trim().is_empty() {
        return Err(refuse(field, "empty"));
    }
    Ok(())
}

fn names(field: &str, values: Option<&[String]>) -> Result<(), TemplateRefusal> {
    for value in values.unwrap_or_default() {
        non_empty(field, value)?;
    }
    Ok(())
}

/// `host.example`, `*.example` or an IP literal: labels of letters, digits
/// and hyphens, the wildcard only as the whole first label.
fn is_host_pattern(host: &str) -> bool {
    let name = host.strip_prefix("*.").unwrap_or(host);
    !name.is_empty()
        && name.len() <= 253
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

/// Check a policy as a whole: its template, and what depends on its match.
/// `"install_grant"` is a voice app's grant, so only a policy that matches
/// `channel_type = "voice"` may name it.
///
/// # Errors
///
/// The first refusal, naming its field.
pub fn validate_policy(
    matching: &InboundPolicyMatch,
    template: &InboundPolicyTemplate,
) -> Result<(), TemplateRefusal> {
    validate_template(template)?;
    if template.credential_scope == Some(CredentialScope::Keyword(CredentialKeyword::InstallGrant))
        && matching.channel_type.as_deref() != Some(VOICE_CHANNEL)
    {
        return Err(refuse(
            "credential_scope",
            "\"install_grant\" is for a policy that matches channel_type \"voice\"",
        ));
    }
    Ok(())
}

/// The built-in policies' names (§ "Built-in policies", "The built-ins' values").
pub mod built_in {
    pub const QUARANTINE: &str = "quarantine";
    pub const BOUND_CONVERSATION: &str = "bound-conversation";
    pub const TRUSTED_TASK: &str = "trusted-task";
    pub const VOICE_AMBIENT: &str = "voice-ambient";
    pub const VOICE_EXPLICIT: &str = "voice-explicit";

    /// The built-ins an organization may only strengthen, never weaken or
    /// delete; their match and priority are fixed.
    pub const PROTECTED: [&str; 2] = [QUARANTINE, VOICE_AMBIENT];
}

/// Whether `name` is a built-in that may only be strengthened.
#[must_use]
pub fn is_protected_built_in(name: &str) -> bool {
    built_in::PROTECTED.contains(&name)
}

fn model_provider_only() -> OrWorkspaceDefault<EgressPolicy> {
    OrWorkspaceDefault::Value(EgressPolicy {
        model_provider: Some(true),
        hosts: Some(Vec::new()),
    })
}

fn workspace_default<T>() -> Option<OrWorkspaceDefault<T>> {
    Some(OrWorkspaceDefault::WorkspaceDefault(
        WorkspaceDefaultKeyword::WorkspaceDefault,
    ))
}

fn caps(minutes: u64, per_source: u64, budget_usd: f64, ahr_mb: u64) -> Caps {
    Caps {
        max_wall_clock_minutes: Some(minutes),
        max_concurrent_per_source: Some(per_source),
        max_budget_usd: Some(budget_usd),
        max_ahr_mb: Some(ahr_mb),
    }
}

/// The quarantine caps: 15 minutes, 1 per source, $0.50, 64 MB.
fn quarantine_caps() -> Caps {
    caps(15, 1, 0.5, 64)
}

fn bound_conversation_template() -> InboundPolicyTemplate {
    InboundPolicyTemplate {
        workspace: Some(BOUND_WORKSPACE.to_string()),
        workspace_access: Some(WorkspaceAccess::ReadOnly),
        starting_point: Some(WORKSPACE_DEFAULT.to_string()),
        sandbox_profile: Some(WORKSPACE_DEFAULT.to_string()),
        executor_selector: workspace_default(),
        egress_policy: workspace_default(),
        credential_scope: Some(CredentialScope::Names(Vec::new())),
        consent_boundary: Some(Vec::new()),
        delivery_rights: Some(DeliveryRights::ReplyOnly),
        caps: Some(caps(30, 2, 2.0, 256)),
        manager_involvement: Some(ManagerInvolvement::Direct),
    }
}

fn trusted_task_template() -> InboundPolicyTemplate {
    InboundPolicyTemplate {
        workspace_access: Some(WorkspaceAccess::ReadWrite),
        credential_scope: Some(CredentialScope::Keyword(
            CredentialKeyword::WorkspaceDefault,
        )),
        delivery_rights: Some(DeliveryRights::Push),
        caps: Some(caps(240, 3, 20.0, 2048)),
        ..bound_conversation_template()
    }
}

/// The `quarantine` template as shipped; it names every field, and a field an
/// organization leaves out of its own `quarantine` takes this value.
#[must_use]
pub fn quarantine_template() -> InboundPolicyTemplate {
    InboundPolicyTemplate {
        workspace: Some(NO_WORKSPACE.to_string()),
        workspace_access: Some(WorkspaceAccess::ReadOnly),
        starting_point: None,
        sandbox_profile: Some(STRONGEST_SANDBOX_PROFILE.to_string()),
        executor_selector: Some(OrWorkspaceDefault::Value(ExecutorSelector::default())),
        egress_policy: Some(model_provider_only()),
        credential_scope: Some(CredentialScope::Names(Vec::new())),
        consent_boundary: Some(Vec::new()),
        delivery_rights: Some(DeliveryRights::ReplyOnly),
        caps: Some(quarantine_caps()),
        manager_involvement: Some(ManagerInvolvement::Triage),
    }
}

/// The five built-in policies with their match and template (§ "The
/// built-ins' values"), each at priority 0. `quarantine` also applies when
/// nothing matches; that fallback is resolution's, not its match's.
#[must_use]
pub fn built_in_policies() -> Vec<InboundPolicyEntry> {
    let entry = |name: &str, matching: InboundPolicyMatch, template: InboundPolicyTemplate| {
        InboundPolicyEntry {
            name: name.to_string(),
            priority: 0,
            matching,
            template,
        }
    };
    let voice = |mode: InputMode| InboundPolicyMatch {
        channel_type: Some(VOICE_CHANNEL.to_string()),
        input_mode: Some(mode),
        ..InboundPolicyMatch::default()
    };
    let bound_user = InboundPolicyMatch {
        binding_state: Some(BindingState::BoundUser),
        ..InboundPolicyMatch::default()
    };
    vec![
        entry(
            built_in::QUARANTINE,
            InboundPolicyMatch {
                binding_state: Some(BindingState::Unbound),
                ..InboundPolicyMatch::default()
            },
            quarantine_template(),
        ),
        entry(
            built_in::BOUND_CONVERSATION,
            bound_user.clone(),
            bound_conversation_template(),
        ),
        entry(
            built_in::TRUSTED_TASK,
            InboundPolicyMatch {
                grant_tier: Some("task.create".to_string()),
                ..bound_user
            },
            trusted_task_template(),
        ),
        entry(
            built_in::VOICE_AMBIENT,
            voice(InputMode::Ambient),
            InboundPolicyTemplate {
                workspace: Some(NO_WORKSPACE.to_string()),
                workspace_access: Some(WorkspaceAccess::ReadOnly),
                starting_point: None,
                sandbox_profile: Some("local".to_string()),
                executor_selector: Some(OrWorkspaceDefault::Value(ExecutorSelector::default())),
                egress_policy: Some(model_provider_only()),
                credential_scope: Some(CredentialScope::Keyword(CredentialKeyword::InstallGrant)),
                consent_boundary: Some(Vec::new()),
                delivery_rights: Some(DeliveryRights::ReplyOnly),
                caps: Some(quarantine_caps()),
                manager_involvement: Some(ManagerInvolvement::Direct),
            },
        ),
        entry(
            built_in::VOICE_EXPLICIT,
            voice(InputMode::Explicit),
            trusted_task_template(),
        ),
    ]
}

/// A template with each field it leaves out taken from `fallback` (the
/// organization's current `quarantine`, itself filled from
/// [`quarantine_template`]); `workspace_access` left out is read-only, and
/// a cap left out takes the fallback's cap.
#[must_use]
pub fn fill_template(
    template: &InboundPolicyTemplate,
    fallback: &InboundPolicyTemplate,
) -> InboundPolicyTemplate {
    let caps = match (&template.caps, &fallback.caps) {
        (Some(own), Some(base)) => Some(Caps {
            max_wall_clock_minutes: own.max_wall_clock_minutes.or(base.max_wall_clock_minutes),
            max_concurrent_per_source: own
                .max_concurrent_per_source
                .or(base.max_concurrent_per_source),
            max_budget_usd: own.max_budget_usd.or(base.max_budget_usd),
            max_ahr_mb: own.max_ahr_mb.or(base.max_ahr_mb),
        }),
        (own, base) => own.clone().or_else(|| base.clone()),
    };
    InboundPolicyTemplate {
        workspace: template.workspace.clone().or_else(|| fallback.workspace.clone()),
        workspace_access: template.workspace_access.or(Some(WorkspaceAccess::ReadOnly)),
        starting_point: template.starting_point.clone().or_else(|| fallback.starting_point.clone()),
        sandbox_profile: template
            .sandbox_profile
            .clone()
            .or_else(|| fallback.sandbox_profile.clone()),
        executor_selector: template
            .executor_selector
            .clone()
            .or_else(|| fallback.executor_selector.clone()),
        egress_policy: template.egress_policy.clone().or_else(|| fallback.egress_policy.clone()),
        credential_scope: template
            .credential_scope
            .clone()
            .or_else(|| fallback.credential_scope.clone()),
        consent_boundary: template
            .consent_boundary
            .clone()
            .or_else(|| fallback.consent_boundary.clone()),
        delivery_rights: template.delivery_rights.or(fallback.delivery_rights),
        caps,
        manager_involvement: template.manager_involvement.or(fallback.manager_involvement),
    }
}

/// Check that `after` is no weaker than `before`, field by field (§ "The
/// built-ins' values", "Strengthening"). Both are compared filled from
/// `fallback`, so a field left out counts as the value it inherits; and a
/// cap may be left out of `after` only where `before` left it out.
///
/// # Errors
///
/// The first field `after` weakens.
pub fn check_strengthening(
    before: &InboundPolicyTemplate,
    after: &InboundPolicyTemplate,
    fallback: &InboundPolicyTemplate,
) -> Result<(), TemplateRefusal> {
    let weaker = |field: &str| {
        Err(refuse(
            field,
            "a protected built-in may only be strengthened",
        ))
    };
    let (raw_before, raw_after) = (before, after);
    let before = fill_template(before, fallback);
    let after = fill_template(after, fallback);

    if !(after.workspace == before.workspace || after.workspace.as_deref() == Some(NO_WORKSPACE)) {
        return weaker("workspace");
    }
    if !(after.workspace_access == before.workspace_access
        || after.workspace_access == Some(WorkspaceAccess::ReadOnly))
    {
        return weaker("workspace_access");
    }
    if !sandbox_no_weaker(
        before.sandbox_profile.as_deref(),
        after.sandbox_profile.as_deref(),
    ) {
        return weaker("sandbox_profile");
    }
    if after.starting_point != before.starting_point {
        return weaker("starting_point");
    }
    if after.executor_selector != before.executor_selector {
        return weaker("executor_selector");
    }
    if !egress_no_weaker(before.egress_policy.as_ref(), after.egress_policy.as_ref()) {
        return weaker("egress_policy");
    }
    if !credentials_no_weaker(
        before.credential_scope.as_ref(),
        after.credential_scope.as_ref(),
    ) {
        return weaker("credential_scope");
    }
    if !subset(
        after.consent_boundary.as_deref(),
        before.consent_boundary.as_deref(),
    ) {
        return weaker("consent_boundary");
    }
    if after.delivery_rights > before.delivery_rights {
        return weaker("delivery_rights");
    }
    if !(after.manager_involvement == before.manager_involvement
        || after.manager_involvement == Some(ManagerInvolvement::Triage))
    {
        return weaker("manager_involvement");
    }
    let (b, a) = (
        before.caps.clone().unwrap_or_default(),
        after.caps.clone().unwrap_or_default(),
    );
    let (rb, ra) = (
        raw_before.caps.clone().unwrap_or_default(),
        raw_after.caps.clone().unwrap_or_default(),
    );
    for (field, before_cap, after_cap, raw_before_set, raw_after_set) in [
        (
            "caps.max_wall_clock_minutes",
            b.max_wall_clock_minutes,
            a.max_wall_clock_minutes,
            rb.max_wall_clock_minutes.is_some(),
            ra.max_wall_clock_minutes.is_some(),
        ),
        (
            "caps.max_concurrent_per_source",
            b.max_concurrent_per_source,
            a.max_concurrent_per_source,
            rb.max_concurrent_per_source.is_some(),
            ra.max_concurrent_per_source.is_some(),
        ),
        (
            "caps.max_ahr_mb",
            b.max_ahr_mb,
            a.max_ahr_mb,
            rb.max_ahr_mb.is_some(),
            ra.max_ahr_mb.is_some(),
        ),
    ] {
        if (raw_before_set && !raw_after_set) || !cap_no_larger(before_cap, after_cap) {
            return weaker(field);
        }
    }
    let budget_dropped = rb.max_budget_usd.is_some() && ra.max_budget_usd.is_none();
    let budget_larger = match (b.max_budget_usd, a.max_budget_usd) {
        (Some(before), Some(after)) => after > before,
        (Some(_), None) => true,
        (None, _) => false,
    };
    if budget_dropped || budget_larger {
        return weaker("caps.max_budget_usd");
    }
    Ok(())
}

/// A cap is no larger: unset (unlimited) before allows anything.
fn cap_no_larger(before: Option<u64>, after: Option<u64>) -> bool {
    match (before, after) {
        (Some(before), Some(after)) => after <= before,
        (Some(_), None) => false,
        (None, _) => true,
    }
}

fn sandbox_no_weaker(before: Option<&str>, after: Option<&str>) -> bool {
    if after == before || after == Some(STRONGEST_SANDBOX_PROFILE) {
        return true;
    }
    let rank = |profile: Option<&str>| {
        profile.and_then(|p| SANDBOX_LADDER.iter().position(|step| *step == p))
    };
    matches!((rank(before), rank(after)), (Some(before), Some(after)) if after <= before)
}

fn egress_no_weaker(
    before: Option<&OrWorkspaceDefault<EgressPolicy>>,
    after: Option<&OrWorkspaceDefault<EgressPolicy>>,
) -> bool {
    match (before, after) {
        (Some(OrWorkspaceDefault::Value(before)), Some(OrWorkspaceDefault::Value(after))) => {
            let provider = |egress: &EgressPolicy| egress.model_provider.unwrap_or(true);
            (provider(after) == provider(before) || !provider(after))
                && subset(after.hosts.as_deref(), before.hosts.as_deref())
        }
        _ => after == before,
    }
}

fn credentials_no_weaker(
    before: Option<&CredentialScope>,
    after: Option<&CredentialScope>,
) -> bool {
    match (before, after) {
        (_, Some(CredentialScope::Names(after))) if after.is_empty() => true,
        (Some(CredentialScope::Names(before)), Some(CredentialScope::Names(after))) => {
            subset(Some(after), Some(before))
        }
        _ => after == before,
    }
}

/// `after` lists nothing `before` does not; a list left out is empty.
fn subset(after: Option<&[String]>, before: Option<&[String]>) -> bool {
    let before = before.unwrap_or_default();
    after.unwrap_or_default().iter().all(|item| before.contains(item))
}
