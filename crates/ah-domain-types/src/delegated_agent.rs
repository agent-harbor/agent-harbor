// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Delegated Agent Layer configuration model (Phase F.1 + F.2).
//!
//! See [`specs/Public/Delegated-Agent-Layer.md`] §"Configuration model"
//! and §"Workspace template model" for the canonical definition.
//!
//! This module is pure data: no protocol, no DB, no business logic.
//! Phase F.1 ships the types + the SQL schema; F.2 ships REST CRUD on
//! top of them; F.3 - F.14 layer behavior (workspace materialization,
//! session lifecycle, tool allowlist enforcement, output filters, draft
//! approval, etc.).
//!
//! # Serde shape
//!
//! All enums use the **internally-tagged** representation (`#[serde(tag
//! = "kind", content = "value")]` for payload-carrying variants, plain
//! externally-tagged for unit-only enums) so the wire shape matches
//! what the spec's worked examples show. The JSON form is the same
//! shape the REST surface accepts, and the same shape the DB persists
//! in its `BLOB` columns — see `crates/ah-local-db/src/delegated_agents.rs`.
//!
//! # ID types
//!
//! Delegated-Agent and Workspace-Template IDs are UUIDv7 strings (the
//! same convention as `NotificationId` in `ah-notification-routing`).
//! Other IDs (`SandboxProfileId`, `ChatOrgInstallId`, `AhUserId`,
//! `TenantId`, `WorkspaceId`, `SecretId`, `KbIndexId`,
//! `NotificationId`) are referenced as plain `String` aliases in this
//! crate because the host-side types live in their own modules
//! (`ah-local-db::tenant::TenantId`, `ah-notification-routing::model::NotificationId`,
//! `ah-bot-manager::ChatOrgInstall::id`, etc.) and we deliberately do
//! not take a build-time dep on those crates from `ah-domain-types`.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

// ---------------------------------------------------------------------
// ID type aliases
// ---------------------------------------------------------------------

/// UUIDv7 string identifying a `DelegatedAgent`.
pub type DelegatedAgentId = String;
/// UUIDv7 string identifying a `WorkspaceTemplate`.
pub type WorkspaceTemplateId = String;
/// UUIDv7 string identifying a `DelegatedAgentSession`.
pub type DelegatedAgentSessionId = String;
/// UUIDv7 string identifying a `PendingDraft`.
pub type PendingDraftId = String;
/// UUID string identifying a tenant. Validated upstream by
/// `ah_local_db::TenantId` when the value enters the DB layer; this
/// crate treats it as an opaque string.
pub type TenantId = String;
/// Identifier for an AH workspace (host-side type lives in
/// `ah-domain-types::workspace`).
pub type WorkspaceId = String;
/// Identifier for an AH end-user account.
pub type AhUserId = String;
/// Identifier for a row in `ah_sandbox_profiles`.
pub type SandboxProfileId = String;
/// Identifier for a row in `chat_org_installs` (the AMPA install).
pub type ChatOrgInstallId = String;
/// Identifier for a `Notification` (UUIDv7 string).
pub type NotificationId = String;
/// Identifier for a knowledge-base index (workspace-template `KbExport`).
pub type KbIndexId = String;
/// Identifier for a host-managed secret (workspace-template `SecretRef`).
pub type SecretId = String;

// ---------------------------------------------------------------------
// DelegatedAgent
// ---------------------------------------------------------------------

/// A constrained external-facing agent the Manager Agent has delegated
/// a narrow mission to. See the spec for the full design rationale.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DelegatedAgent {
    pub id: DelegatedAgentId,
    pub tenant_id: TenantId,
    pub workspace_id: WorkspaceId,
    pub name: String,
    pub purpose: String,
    pub created_by_ah_user_id: AhUserId,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub status: DelegatedAgentStatus,

    // Execution
    pub sandbox_profile_id: SandboxProfileId,
    pub workspace_template_id: WorkspaceTemplateId,

    // Session lifecycle
    pub session_scope: SessionScope,
    pub session_ttl_secs: u32,
    pub session_max_messages: u32,
    pub session_max_concurrent: u32,

    // Tool scope
    pub ampa_adapter_installs: Vec<ChatOrgInstallId>,
    pub custom_tools_per_adapter: BTreeMap<ChatOrgInstallId, Vec<String>>,
    pub network_agnostic_tools: Vec<String>,
    pub external_mcp_tools: Vec<String>,
    pub self_reflection_tool_enabled: bool,
    pub self_reflection_scope: SelfReflectionScope,
    pub self_reflection_max_lookback_days: u32,

    // Monitor / engagement
    pub feeds: Vec<MonitorFeed>,
    pub mention_triggers: Vec<MentionTrigger>,
    pub follow_list: Vec<FollowTarget>,
    pub rate_inbound_per_hour: u32,
    pub engagement_filter: EngagementFilter,

    // Output policy
    pub outbound_policy: OutboundPolicy,
    pub output_filters: Vec<OutputFilter>,
    pub rate_outbound_per_hour: u32,
    pub rate_outbound_per_day: u32,
    pub rate_outbound_per_target_per_day: u32,
    pub cost_budget_per_month_usd: f64,

    // Identity (per-network rendering)
    pub display_name: String,
    pub avatar_url: Option<String>,
    pub bio: Option<String>,
    pub cannot_impersonate: Vec<String>,

    // Audit
    pub audit_log_level: AuditLogLevel,
    pub audit_retention_days: u32,

    /// Whether non-VM sandbox tiers (container, restricted_local) are
    /// allowed for this agent. Default false; opt-in only.
    #[serde(default)]
    pub allow_lower_tier_sandbox: bool,
    /// Whether wildcard network egress is allowed (heavily logged when
    /// true). Default false; opt-in only.
    #[serde(default)]
    pub allow_wildcard_egress: bool,

    /// F.13: persistent flag set when the QuotaGate observes the
    /// monthly cost budget has been exhausted.  Causes inbound
    /// engagement + outbound dispatch to short-circuit until an
    /// operator clears the flag (the un-pause workflow ships in a
    /// later milestone; F.13 only sets the bit and emits an operator
    /// notification).
    #[serde(default)]
    pub paused_due_to_cost_budget: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DelegatedAgentStatus {
    Active,
    Paused,
    Revoked,
    Quarantined,
}

impl DelegatedAgentStatus {
    /// Stable on-disk tag (the snake_case form, identical to the JSON
    /// serialization). Used by the DB layer to round-trip the enum
    /// through a `TEXT` column.
    pub fn as_db_str(self) -> &'static str {
        match self {
            DelegatedAgentStatus::Active => "active",
            DelegatedAgentStatus::Paused => "paused",
            DelegatedAgentStatus::Revoked => "revoked",
            DelegatedAgentStatus::Quarantined => "quarantined",
        }
    }

    /// Parse the stable on-disk tag (the snake_case form).
    pub fn from_db_str(s: &str) -> Option<Self> {
        match s {
            "active" => Some(Self::Active),
            "paused" => Some(Self::Paused),
            "revoked" => Some(Self::Revoked),
            "quarantined" => Some(Self::Quarantined),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionScope {
    Thread,
    Burst,
    Single,
}

impl SessionScope {
    pub fn as_db_str(self) -> &'static str {
        match self {
            SessionScope::Thread => "thread",
            SessionScope::Burst => "burst",
            SessionScope::Single => "single",
        }
    }
    pub fn from_db_str(s: &str) -> Option<Self> {
        match s {
            "thread" => Some(Self::Thread),
            "burst" => Some(Self::Burst),
            "single" => Some(Self::Single),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelfReflectionScope {
    /// Restricted to the current session's scope_key.
    OwnThreadsOnly,
    /// All of this delegated agent's history.
    OwnActivity,
    /// Includes other delegated agents in the same tenant (rare).
    OwnTenantHistory,
}

impl SelfReflectionScope {
    pub fn as_db_str(self) -> &'static str {
        match self {
            SelfReflectionScope::OwnThreadsOnly => "own_threads_only",
            SelfReflectionScope::OwnActivity => "own_activity",
            SelfReflectionScope::OwnTenantHistory => "own_tenant_history",
        }
    }
    pub fn from_db_str(s: &str) -> Option<Self> {
        match s {
            "own_threads_only" => Some(Self::OwnThreadsOnly),
            "own_activity" => Some(Self::OwnActivity),
            "own_tenant_history" => Some(Self::OwnTenantHistory),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditLogLevel {
    Summary,
    Detailed,
    FullTrace,
}

impl AuditLogLevel {
    pub fn as_db_str(self) -> &'static str {
        match self {
            AuditLogLevel::Summary => "summary",
            AuditLogLevel::Detailed => "detailed",
            AuditLogLevel::FullTrace => "full_trace",
        }
    }
    pub fn from_db_str(s: &str) -> Option<Self> {
        match s {
            "summary" => Some(Self::Summary),
            "detailed" => Some(Self::Detailed),
            "full_trace" => Some(Self::FullTrace),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------
// Monitor / engagement
// ---------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorFeed {
    pub install_id: ChatOrgInstallId,
    pub kind: FeedKind,
    /// Hashtag, account handle, project id, etc.
    pub identifier: String,
    /// For poll-mode adapters; `None` for push-mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_interval_secs: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedKind {
    Hashtag,
    Account,
    Stream,
    Topic,
    Repo,
    Mentions,
    ListMembers,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MentionTrigger {
    /// `None` = match any install.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_id: Option<ChatOrgInstallId>,
    pub pattern: TriggerPattern,
    #[serde(default)]
    pub case_sensitive: bool,
}

/// Adjacently-tagged enum so payload variants like `Keyword { word,
/// fuzzy }` serialize as `{ "kind": "keyword", "value": { ... } }`. We
/// deliberately do not use the internal tag (a la
/// `#[serde(tag = "kind")]`) because the `BotHandle` unit variant
/// would then need an internally-tagged-without-content shape — JSON is
/// tolerant of both, but the adjacent form is what every other Phase A
/// enum in the codebase uses for consistency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum TriggerPattern {
    Substring(String),
    Regex(String),
    /// Platform-native @-mention (resolved by the adapter).
    BotHandle,
    Keyword {
        word: String,
        fuzzy: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FollowTarget {
    pub install_id: ChatOrgInstallId,
    /// User handle, account, group.
    pub identifier: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct EngagementFilter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_author_reputation: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_author_age_days: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_followers: Option<u32>,
    #[serde(default)]
    pub block_authors: Vec<String>,
    #[serde(default)]
    pub block_keywords: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_languages: Option<Vec<String>>,
    /// 0.0-1.0; reject if classifier score > threshold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spam_classifier_threshold: Option<f32>,
    #[serde(default)]
    pub custom_rules: Vec<EngagementRule>,
}

/// Open-ended per-tenant rule. The runtime evaluator (F.7) interprets
/// the `expression` against the inbound event; this crate keeps the
/// shape stable but does not interpret it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngagementRule {
    pub name: String,
    pub expression: String,
}

// ---------------------------------------------------------------------
// Outbound policy + filters
// ---------------------------------------------------------------------

/// Adjacently-tagged to keep payload variants ergonomic while staying
/// compatible with the spec's JSON examples (`{ "Hybrid": { ... } }` in
/// the worked example uses externally-tagged form; we adopt the
/// adjacent form because it pluralizes better with the unit
/// `Autonomous` variant).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum OutboundPolicy {
    /// Send autonomously; output_filters still apply.
    Autonomous,
    /// All outbound queues as a draft for human approval.
    DraftForApproval {
        approver_user_ids: Vec<AhUserId>,
        approval_timeout_secs: u32,
    },
    /// Hybrid: kinds in `autonomous_kinds` go through the autonomous
    /// path; everything else queues as a draft.
    Hybrid {
        autonomous_kinds: Vec<OutboundKind>,
        approver_user_ids: Vec<AhUserId>,
        approval_timeout_secs: u32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboundKind {
    Post,
    Reply,
    Mention,
    Reaction,
    Boost,
    Like,
    Follow,
    Vote,
    Edit,
    Delete,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum OutputFilter {
    /// Block outbound containing PII patterns (SSN-like,
    /// credit-card-like, etc.).
    PiiPattern { redact_or_block: RedactOrBlock },
    /// Block outbound containing internal-only URLs.
    InternalUrlBlocklist { domains: Vec<String> },
    /// Block API-key-shaped tokens (`sk-*`, `ghp_*`, etc.).
    ApiKeyShape,
    /// Block specific keywords.
    KeywordBlocklist { keywords: Vec<String> },
    /// Block based on classifier model.
    ClassifierThreshold { name: String, max_score: f32 },
    /// Custom regex.
    Regex {
        pattern: String,
        action: FilterAction,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedactOrBlock {
    Redact,
    Block,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum FilterAction {
    Block,
    Mutate { replacement: String },
}

// ---------------------------------------------------------------------
// Workspace template
// ---------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceTemplate {
    pub id: WorkspaceTemplateId,
    pub tenant_id: TenantId,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub components: Vec<WorkspaceTemplateComponent>,
    /// Subdir paths preserved within a session, wiped between sessions
    /// (e.g. `["notes/"]`).
    #[serde(default)]
    pub ephemeral_dirs: Vec<String>,
    pub created_by_ah_user_id: AhUserId,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Each variant is one materialization recipe. See the spec for the
/// authoritative semantics of each.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum WorkspaceTemplateComponent {
    /// Write literal content at a path.
    LiteralFile {
        /// Workspace-relative path.
        path: String,
        content: String,
        format: ContentFormat,
        /// POSIX file mode (e.g. 0o644).
        mode: u32,
    },

    /// Clone a (sparse subset of a) git repository.
    RepoClone {
        url: String,
        /// Branch, tag, or commit. `r#ref` so the field name matches
        /// the spec verbatim despite Rust's keyword reservation.
        #[serde(rename = "ref")]
        r#ref: String,
        /// Pathspecs for sparse-checkout.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sparse_paths: Option<Vec<String>>,
        target_subdir: String,
        /// Shallow-clone depth; `None` = full history.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        depth: Option<u32>,
        #[serde(default)]
        submodules: bool,
    },

    /// Export a knowledge-base index as files.
    KbExport {
        index_id: KbIndexId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        filter: Option<KbExportFilter>,
        target_subdir: String,
        format: KbExportFormat,
    },

    /// Synthetic document built by the host from configured sources.
    SyntheticDoc {
        /// e.g. `manager://launch-plan`.
        source_url: String,
        target_path: String,
    },

    /// Mount a secret read-only at runtime (not materialized to disk).
    SecretRef {
        secret_id: SecretId,
        target_path: String,
        mode: u32,
        mount_kind: SecretMountKind,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentFormat {
    PlainText,
    Markdown,
    Yaml,
    Json,
    Toml,
}

/// Filter the KB export down to a subset of documents. Shape kept open
/// because the F.3 materializer will interpret it; F.1 only stores it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct KbExportFilter {
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_documents: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KbExportFormat {
    Markdown,
    Json,
    PlainText,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum SecretMountKind {
    /// File visible only to the sandbox process; not persisted to
    /// the workspace dir.
    TmpfsMount,
    /// Token streamed in via environment variable.
    EnvVar { var_name: String },
}

// ---------------------------------------------------------------------
// DelegatedAgentSession (Phase F.4)
// ---------------------------------------------------------------------

/// A per-thread / per-burst session record.  See Phase F spec
/// §"Session lifetime data model".
///
/// One [`DelegatedAgentSession`] corresponds to a sandbox + materialized
/// workspace + LLM session triple that processes inbound messages on
/// one stable `scope_key`.  The session's lifetime is bounded by
/// `expires_at`; the session reaper transitions expired rows to
/// [`SessionState::Expired`] and tears down the sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DelegatedAgentSession {
    /// UUIDv7 identifier.
    pub id: DelegatedAgentSessionId,
    /// Owning agent.
    pub delegated_agent_id: DelegatedAgentId,
    /// Scope-key derived from the agent's `session_scope` and the
    /// inbound's identifiers.  Two inbounds sharing a `scope_key`
    /// share a session.
    pub scope_key: String,
    /// Opaque sandbox handle bytes.  The host's sandbox subsystem
    /// owns the format; this crate round-trips it.
    pub sandbox_handle: Vec<u8>,
    /// Absolute path to the per-session materialized workspace.
    pub workspace_path: String,
    /// Executor that holds the sandbox (host placement decision).
    pub executor_id: String,
    /// When the session was first provisioned.
    pub started_at: DateTime<Utc>,
    /// Last time inbound was processed (or `Awaiting` was paused).
    pub last_activity_at: DateTime<Utc>,
    /// Idle TTL deadline.  When the reaper sees this in the past it
    /// transitions the row to [`SessionState::Expired`].
    pub expires_at: DateTime<Utc>,
    /// Number of inbound messages processed in this session.
    pub message_count: u32,
    /// Lifecycle state; see [`SessionState`].
    pub state: SessionState,
}

/// Lifecycle states for a [`DelegatedAgentSession`].
///
/// The allowed transitions form a small DAG; see
/// `ah-delegated-agent-session::SessionStateMachine` for the
/// authoritative list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum SessionState {
    /// Provisioning the sandbox + materializing the workspace.
    Provisioning,
    /// Sandbox is up; ready to process inbound.
    Active,
    /// Paused waiting for an external signal (draft approval,
    /// human-attention, AMPA in-flight).  Idle TTL is paused.
    Awaiting(AwaitingReason),
    /// TTL elapsed; sandbox torn down.
    Expired,
    /// Operator-terminated; sandbox torn down.
    Terminated,
    /// Provisioning or runtime error; sandbox torn down if it ever
    /// came up.
    Failed,
}

/// Why a session is in the [`SessionState::Awaiting`] state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum AwaitingReason {
    /// Waiting on a draft approval (Phase F.9).
    DraftApproval {
        /// Notification id correlated with the draft.
        notification_id: NotificationId,
    },
    /// Waiting on a human-attention request (Notification Routing
    /// `ampa_request_human_attention`).
    HumanAttention {
        /// Notification id correlated with the request.
        notification_id: NotificationId,
    },
    /// Waiting on an in-flight AMPA call.
    AmpaInFlight,
}

/// One row in `delegated_agent_audit_log`.  Populated incrementally as
/// the delegated-agent runtime ships more behavior (F.6 onward); the
/// F.4 milestone surfaces the read path so the manager-agent operator
/// surface can page through entries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditLogEntry {
    /// Append-only auto-increment id.  Stable enough to serve as the
    /// secondary sort key inside the cursor encoding.
    pub id: i64,
    /// Owning agent.
    pub delegated_agent_id: DelegatedAgentId,
    /// Owning session, when the entry was captured inside a session's
    /// hot path.  Some entries (e.g. `engagement_reject` for inbound
    /// rejected before a session was created) carry `None`.
    pub session_id: Option<DelegatedAgentSessionId>,
    /// When the entry was captured.
    pub ts: DateTime<Utc>,
    /// Categorical tag — matches one of the values listed in the
    /// `kind` column comment in the F.1 migration (e.g. `inbound`,
    /// `tool_call`, `outbound`, `draft`, `approval`,
    /// `policy_violation`, `sandbox_event`, `filtered_inbound`,
    /// `engagement_reject`, `quota_exceeded`).
    pub kind: String,
    /// JSON payload.  Shape depends on `kind`; the F.4 read path
    /// returns it verbatim and lets the caller interpret.
    pub payload: serde_json::Value,
    /// Optional JSON list of redactions applied to `payload` before
    /// persistence.  `None` when no redaction layer ran.
    pub redactions_applied: Option<serde_json::Value>,
}

impl SessionState {
    /// Stable on-disk tag.  The DB stores the simple variants as
    /// plain strings and the `Awaiting` variants as `"awaiting:..."`
    /// with the reason kind appended.  The full reason payload
    /// (notification_id) is stored alongside in JSON when needed by
    /// the session row's auxiliary column; this helper covers the
    /// tag-only encoding used by the indexed `state` column.
    pub fn as_db_tag(&self) -> &'static str {
        match self {
            SessionState::Provisioning => "provisioning",
            SessionState::Active => "active",
            SessionState::Awaiting(AwaitingReason::DraftApproval { .. }) => {
                "awaiting:draft_approval"
            }
            SessionState::Awaiting(AwaitingReason::HumanAttention { .. }) => {
                "awaiting:human_attention"
            }
            SessionState::Awaiting(AwaitingReason::AmpaInFlight) => "awaiting:ampa_in_flight",
            SessionState::Expired => "expired",
            SessionState::Terminated => "terminated",
            SessionState::Failed => "failed",
        }
    }

    /// True when the session is in any `Awaiting(_)` variant.
    pub fn is_awaiting(&self) -> bool {
        matches!(self, SessionState::Awaiting(_))
    }

    /// True for `Expired`, `Terminated`, `Failed`.  Once a session
    /// reaches a terminal state it never leaves it.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            SessionState::Expired | SessionState::Terminated | SessionState::Failed
        )
    }
}

// ---------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_engagement_filter() -> EngagementFilter {
        EngagementFilter {
            min_author_reputation: Some(10),
            min_author_age_days: Some(30),
            min_followers: Some(5),
            block_authors: vec!["@spammer".into()],
            block_keywords: vec!["spam".into(), "promo".into()],
            allowed_languages: Some(vec!["en".into(), "de".into()]),
            spam_classifier_threshold: Some(0.75),
            custom_rules: vec![EngagementRule {
                name: "no-crypto".into(),
                expression: "!contains(body, 'crypto')".into(),
            }],
        }
    }

    fn sample_delegated_agent() -> DelegatedAgent {
        let now = Utc::now();
        let mut tools = BTreeMap::new();
        tools.insert(
            "install-1".to_string(),
            vec![
                "mastodon_post_toot".to_string(),
                "mastodon_reply".to_string(),
            ],
        );
        DelegatedAgent {
            id: "01900000-0000-7000-8000-000000000001".into(),
            tenant_id: "00000000-0000-0000-0000-000000000000".into(),
            workspace_id: "ws-1".into(),
            name: "acme-mastodon-growth".into(),
            purpose: "Promote Acme's devops tooling".into(),
            created_by_ah_user_id: "user-1".into(),
            created_at: now,
            updated_at: now,
            status: DelegatedAgentStatus::Active,
            sandbox_profile_id: "vm-class-isolated".into(),
            workspace_template_id: "tpl-1".into(),
            session_scope: SessionScope::Thread,
            session_ttl_secs: 3600,
            session_max_messages: 30,
            session_max_concurrent: 5,
            ampa_adapter_installs: vec!["install-1".into()],
            custom_tools_per_adapter: tools,
            network_agnostic_tools: vec!["chat_search_messages".into()],
            external_mcp_tools: vec![],
            self_reflection_tool_enabled: true,
            self_reflection_scope: SelfReflectionScope::OwnActivity,
            self_reflection_max_lookback_days: 30,
            feeds: vec![MonitorFeed {
                install_id: "install-1".into(),
                kind: FeedKind::Hashtag,
                identifier: "#devops".into(),
                poll_interval_secs: Some(60),
            }],
            mention_triggers: vec![
                MentionTrigger {
                    install_id: None,
                    pattern: TriggerPattern::Keyword {
                        word: "deployment".into(),
                        fuzzy: false,
                    },
                    case_sensitive: false,
                },
                MentionTrigger {
                    install_id: Some("install-1".into()),
                    pattern: TriggerPattern::BotHandle,
                    case_sensitive: false,
                },
                MentionTrigger {
                    install_id: None,
                    pattern: TriggerPattern::Regex("\\bacme\\b".into()),
                    case_sensitive: true,
                },
                MentionTrigger {
                    install_id: None,
                    pattern: TriggerPattern::Substring("DevOps".into()),
                    case_sensitive: false,
                },
            ],
            follow_list: vec![FollowTarget {
                install_id: "install-1".into(),
                identifier: "@devops_news".into(),
            }],
            rate_inbound_per_hour: 100,
            engagement_filter: sample_engagement_filter(),
            outbound_policy: OutboundPolicy::Hybrid {
                autonomous_kinds: vec![OutboundKind::Boost, OutboundKind::Like],
                approver_user_ids: vec!["user-1".into()],
                approval_timeout_secs: 7200,
            },
            output_filters: vec![
                OutputFilter::PiiPattern {
                    redact_or_block: RedactOrBlock::Block,
                },
                OutputFilter::InternalUrlBlocklist {
                    domains: vec!["internal.acme.com".into()],
                },
                OutputFilter::ApiKeyShape,
                OutputFilter::KeywordBlocklist {
                    keywords: vec!["secret".into()],
                },
                OutputFilter::ClassifierThreshold {
                    name: "toxic".into(),
                    max_score: 0.8,
                },
                OutputFilter::Regex {
                    pattern: "(?i)not yet released".into(),
                    action: FilterAction::Mutate {
                        replacement: "[REDACTED]".into(),
                    },
                },
            ],
            rate_outbound_per_hour: 10,
            rate_outbound_per_day: 50,
            rate_outbound_per_target_per_day: 3,
            cost_budget_per_month_usd: 50.0,
            display_name: "Acme Growth".into(),
            avatar_url: Some("https://acme.com/avatars/growth.png".into()),
            bio: Some("Bot account.".into()),
            cannot_impersonate: vec!["@ceo".into()],
            audit_log_level: AuditLogLevel::Detailed,
            audit_retention_days: 365,
            allow_lower_tier_sandbox: false,
            allow_wildcard_egress: false,
            paused_due_to_cost_budget: false,
        }
    }

    fn sample_workspace_template() -> WorkspaceTemplate {
        let now = Utc::now();
        WorkspaceTemplate {
            id: "tpl-1".into(),
            tenant_id: "00000000-0000-0000-0000-000000000000".into(),
            name: "acme-mastodon-marketing".into(),
            description: Some("Promotes Acme product docs".into()),
            components: vec![
                WorkspaceTemplateComponent::LiteralFile {
                    path: "AGENTS.md".into(),
                    content: "# Acme Growth Agent\n".into(),
                    format: ContentFormat::Markdown,
                    mode: 0o644,
                },
                WorkspaceTemplateComponent::RepoClone {
                    url: "https://github.com/acme/product-docs".into(),
                    r#ref: "main".into(),
                    sparse_paths: Some(vec!["docs/public/**".into()]),
                    target_subdir: "docs/product".into(),
                    depth: Some(1),
                    submodules: false,
                },
                WorkspaceTemplateComponent::KbExport {
                    index_id: "kb-1".into(),
                    filter: Some(KbExportFilter {
                        tags: vec!["public".into()],
                        since: None,
                        max_documents: Some(100),
                    }),
                    target_subdir: "docs/kb".into(),
                    format: KbExportFormat::Markdown,
                },
                WorkspaceTemplateComponent::SyntheticDoc {
                    source_url: "manager://launch-plan".into(),
                    target_path: "docs/strategy/launch.md".into(),
                },
                WorkspaceTemplateComponent::SecretRef {
                    secret_id: "secret-mastodon-token".into(),
                    target_path: "/run/secrets/mastodon".into(),
                    mode: 0o400,
                    mount_kind: SecretMountKind::TmpfsMount,
                },
                WorkspaceTemplateComponent::SecretRef {
                    secret_id: "secret-llm-key".into(),
                    target_path: "ENV".into(),
                    mode: 0o400,
                    mount_kind: SecretMountKind::EnvVar {
                        var_name: "LLM_API_KEY".into(),
                    },
                },
            ],
            ephemeral_dirs: vec!["notes/".into()],
            created_by_ah_user_id: "user-1".into(),
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn delegated_agent_serde_round_trip_all_kinds() {
        // Exercise every status, scope, policy variant in turn, and the full
        // populated sample.
        let original = sample_delegated_agent();
        let json = serde_json::to_string(&original).expect("serialize");
        let parsed: DelegatedAgent = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed, original);

        // DelegatedAgentStatus: each variant round-trips.
        for status in [
            DelegatedAgentStatus::Active,
            DelegatedAgentStatus::Paused,
            DelegatedAgentStatus::Revoked,
            DelegatedAgentStatus::Quarantined,
        ] {
            let mut agent = original.clone();
            agent.status = status;
            let json = serde_json::to_string(&agent).unwrap();
            let parsed: DelegatedAgent = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed.status, status);
        }

        // SessionScope: each variant round-trips.
        for scope in [
            SessionScope::Thread,
            SessionScope::Burst,
            SessionScope::Single,
        ] {
            let mut agent = original.clone();
            agent.session_scope = scope;
            let json = serde_json::to_string(&agent).unwrap();
            let parsed: DelegatedAgent = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed.session_scope, scope);
        }

        // SelfReflectionScope.
        for scope in [
            SelfReflectionScope::OwnThreadsOnly,
            SelfReflectionScope::OwnActivity,
            SelfReflectionScope::OwnTenantHistory,
        ] {
            let mut agent = original.clone();
            agent.self_reflection_scope = scope;
            let json = serde_json::to_string(&agent).unwrap();
            let parsed: DelegatedAgent = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed.self_reflection_scope, scope);
        }

        // AuditLogLevel.
        for level in [
            AuditLogLevel::Summary,
            AuditLogLevel::Detailed,
            AuditLogLevel::FullTrace,
        ] {
            let mut agent = original.clone();
            agent.audit_log_level = level;
            let json = serde_json::to_string(&agent).unwrap();
            let parsed: DelegatedAgent = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed.audit_log_level, level);
        }

        // OutboundPolicy: every variant.
        for policy in [
            OutboundPolicy::Autonomous,
            OutboundPolicy::DraftForApproval {
                approver_user_ids: vec!["u".into()],
                approval_timeout_secs: 60,
            },
            OutboundPolicy::Hybrid {
                autonomous_kinds: vec![OutboundKind::Like, OutboundKind::Boost],
                approver_user_ids: vec!["u".into()],
                approval_timeout_secs: 60,
            },
        ] {
            let mut agent = original.clone();
            agent.outbound_policy = policy.clone();
            let json = serde_json::to_string(&agent).unwrap();
            let parsed: DelegatedAgent = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed.outbound_policy, policy);
        }

        // TriggerPattern: every variant covered in sample, but double-check
        // standalone serialization.
        for pattern in [
            TriggerPattern::Substring("hi".into()),
            TriggerPattern::Regex("hi".into()),
            TriggerPattern::BotHandle,
            TriggerPattern::Keyword {
                word: "hi".into(),
                fuzzy: true,
            },
        ] {
            let json = serde_json::to_string(&pattern).unwrap();
            let parsed: TriggerPattern = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed, pattern);
        }

        // OutboundKind: every variant.
        for kind in [
            OutboundKind::Post,
            OutboundKind::Reply,
            OutboundKind::Mention,
            OutboundKind::Reaction,
            OutboundKind::Boost,
            OutboundKind::Like,
            OutboundKind::Follow,
            OutboundKind::Vote,
            OutboundKind::Edit,
            OutboundKind::Delete,
        ] {
            let json = serde_json::to_string(&kind).unwrap();
            let parsed: OutboundKind = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed, kind);
        }
    }

    #[test]
    fn workspace_template_serde_round_trip_all_components() {
        let original = sample_workspace_template();
        let json = serde_json::to_string(&original).expect("serialize");
        let parsed: WorkspaceTemplate = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed, original);

        // Each component variant individually.
        for component in [
            WorkspaceTemplateComponent::LiteralFile {
                path: "AGENTS.md".into(),
                content: "x".into(),
                format: ContentFormat::Markdown,
                mode: 0o644,
            },
            WorkspaceTemplateComponent::RepoClone {
                url: "https://x/y".into(),
                r#ref: "main".into(),
                sparse_paths: None,
                target_subdir: "docs".into(),
                depth: None,
                submodules: false,
            },
            WorkspaceTemplateComponent::KbExport {
                index_id: "kb".into(),
                filter: None,
                target_subdir: "kb".into(),
                format: KbExportFormat::Json,
            },
            WorkspaceTemplateComponent::SyntheticDoc {
                source_url: "manager://x".into(),
                target_path: "x.md".into(),
            },
            WorkspaceTemplateComponent::SecretRef {
                secret_id: "s".into(),
                target_path: "/x".into(),
                mode: 0o400,
                mount_kind: SecretMountKind::TmpfsMount,
            },
            WorkspaceTemplateComponent::SecretRef {
                secret_id: "s".into(),
                target_path: "ENV".into(),
                mode: 0o400,
                mount_kind: SecretMountKind::EnvVar {
                    var_name: "X".into(),
                },
            },
        ] {
            let json = serde_json::to_string(&component).unwrap();
            let parsed: WorkspaceTemplateComponent = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed, component);
        }

        // ContentFormat
        for format in [
            ContentFormat::PlainText,
            ContentFormat::Markdown,
            ContentFormat::Yaml,
            ContentFormat::Json,
            ContentFormat::Toml,
        ] {
            let json = serde_json::to_string(&format).unwrap();
            let parsed: ContentFormat = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed, format);
        }

        // KbExportFormat
        for format in [
            KbExportFormat::Markdown,
            KbExportFormat::Json,
            KbExportFormat::PlainText,
        ] {
            let json = serde_json::to_string(&format).unwrap();
            let parsed: KbExportFormat = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed, format);
        }
    }

    #[test]
    fn output_filter_serde_round_trip_all_variants() {
        for filter in [
            OutputFilter::PiiPattern {
                redact_or_block: RedactOrBlock::Block,
            },
            OutputFilter::PiiPattern {
                redact_or_block: RedactOrBlock::Redact,
            },
            OutputFilter::InternalUrlBlocklist {
                domains: vec!["a.com".into()],
            },
            OutputFilter::ApiKeyShape,
            OutputFilter::KeywordBlocklist {
                keywords: vec!["k".into()],
            },
            OutputFilter::ClassifierThreshold {
                name: "toxic".into(),
                max_score: 0.8,
            },
            OutputFilter::Regex {
                pattern: "x".into(),
                action: FilterAction::Block,
            },
            OutputFilter::Regex {
                pattern: "x".into(),
                action: FilterAction::Mutate {
                    replacement: "y".into(),
                },
            },
        ] {
            let json = serde_json::to_string(&filter).unwrap();
            let parsed: OutputFilter = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed, filter);
        }
    }

    #[test]
    fn db_str_round_trip_all_enum_tags() {
        for s in [
            DelegatedAgentStatus::Active,
            DelegatedAgentStatus::Paused,
            DelegatedAgentStatus::Revoked,
            DelegatedAgentStatus::Quarantined,
        ] {
            assert_eq!(DelegatedAgentStatus::from_db_str(s.as_db_str()), Some(s));
        }
        for s in [
            SessionScope::Thread,
            SessionScope::Burst,
            SessionScope::Single,
        ] {
            assert_eq!(SessionScope::from_db_str(s.as_db_str()), Some(s));
        }
        for s in [
            SelfReflectionScope::OwnThreadsOnly,
            SelfReflectionScope::OwnActivity,
            SelfReflectionScope::OwnTenantHistory,
        ] {
            assert_eq!(SelfReflectionScope::from_db_str(s.as_db_str()), Some(s));
        }
        for s in [
            AuditLogLevel::Summary,
            AuditLogLevel::Detailed,
            AuditLogLevel::FullTrace,
        ] {
            assert_eq!(AuditLogLevel::from_db_str(s.as_db_str()), Some(s));
        }
        assert!(DelegatedAgentStatus::from_db_str("nope").is_none());
        assert!(SessionScope::from_db_str("").is_none());
    }
}
