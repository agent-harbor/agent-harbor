// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **request-category vocabulary** shared between org policy and the
//! consent machinery ([`specs/Organizational-Context.md`] §"Request
//! categories").
//!
//! Categories are the single vocabulary that the org-context resolver
//! ([`ah-org-context`]), the share/authority framework in this crate
//! ([`crate::sharing`], [`crate::suggestions`]), and the (future) message-policy
//! evaluator all name. Keeping the enum here — a leaf contract crate depending
//! only on `ah-config-types` + `ah-domain-types` — lets those consumers share
//! one vocabulary without a dependency cycle.
//!
//! The dotted string forms (`task.create`, `task.steer`, …) are the
//! authoritative wire spelling from the spec's category table and MUST match it
//! field-for-field. The `"*"` wildcard from the spec is **not** an enum variant:
//! it is a resolver concept (a role that grants every category), handled where
//! grants are resolved rather than in this closed vocabulary.

use serde::{Deserialize, Serialize};

/// A request category — the vocabulary shared between `.ah/org/` role grants and
/// the consent/approval machinery.
///
/// The string form of each variant is the dotted name from
/// `Organizational-Context.md` §"Request categories"; use [`RequestCategory::as_str`]
/// / [`RequestCategory::parse`] to cross the wire boundary. The `"*"` wildcard is
/// deliberately absent — it is resolved as "holds every category", not a value in
/// this closed set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RequestCategory {
    /// `task.create` — start new agent work in the workspace.
    TaskCreate,
    /// `task.steer` — send follow-up instructions to running sessions.
    TaskSteer,
    /// `feedback.answer` — answer an agent's open feedback request on the
    /// developer's behalf.
    FeedbackAnswer,
    /// `product.decision` — decide open product questions (changes
    /// `[status:proposed]` items).
    ProductDecision,
    /// `requirements.change` — modify authoritative requirements /
    /// `:origin: developer` content.
    RequirementsChange,
    /// `publication.approve` — approve outward-facing actions (posts, releases,
    /// emails, PRs to public repos).
    PublicationApprove,
    /// `spend.approve` — approve agent-initiated spending, within the person's
    /// envelope.
    SpendApprove,
    /// `legal.approve` — approve legal sign-off actions: contracts, MSAs/DPAs
    /// and compliance filings. Never auto-answerable by the Manager (it has no
    /// consent-boundary flag) and, unlike `spend.approve`, carries no spend
    /// envelope gate.
    LegalApprove,
    /// `org.change` — modify `.ah/org/` itself.
    OrgChange,
}

impl RequestCategory {
    /// Every request category, in spec-table order.
    pub const ALL: [RequestCategory; 9] = [
        RequestCategory::TaskCreate,
        RequestCategory::TaskSteer,
        RequestCategory::FeedbackAnswer,
        RequestCategory::ProductDecision,
        RequestCategory::RequirementsChange,
        RequestCategory::PublicationApprove,
        RequestCategory::SpendApprove,
        RequestCategory::LegalApprove,
        RequestCategory::OrgChange,
    ];

    /// The authoritative dotted wire spelling from the spec's category table.
    pub fn as_str(self) -> &'static str {
        match self {
            RequestCategory::TaskCreate => "task.create",
            RequestCategory::TaskSteer => "task.steer",
            RequestCategory::FeedbackAnswer => "feedback.answer",
            RequestCategory::ProductDecision => "product.decision",
            RequestCategory::RequirementsChange => "requirements.change",
            RequestCategory::PublicationApprove => "publication.approve",
            RequestCategory::SpendApprove => "spend.approve",
            RequestCategory::LegalApprove => "legal.approve",
            RequestCategory::OrgChange => "org.change",
        }
    }

    /// Parse a dotted category name. Returns `None` for the `"*"` wildcard (a
    /// resolver concept, not a category) and for any unknown token.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "task.create" => Some(RequestCategory::TaskCreate),
            "task.steer" => Some(RequestCategory::TaskSteer),
            "feedback.answer" => Some(RequestCategory::FeedbackAnswer),
            "product.decision" => Some(RequestCategory::ProductDecision),
            "requirements.change" => Some(RequestCategory::RequirementsChange),
            "publication.approve" => Some(RequestCategory::PublicationApprove),
            "spend.approve" => Some(RequestCategory::SpendApprove),
            "legal.approve" => Some(RequestCategory::LegalApprove),
            "org.change" => Some(RequestCategory::OrgChange),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Org-Chart & Heartbeat projection (`GET /api/v1/workspaces/{id}/org-chart`)
// ---------------------------------------------------------------------------
//
// The wire shape of the workspace Org-Chart projection of
// `specs/Workspace-Templates.md` §"WebUI Org-Chart and Heartbeat View" ->
// "REST API Contract". The projection is *deterministic*: everything structural
// (roles, people, escalation chains, declared schedule cadences, the
// circuit-breaker ceilings) comes from the merged workspace configuration, so
// an offline or newly initialized workspace renders completely. Anything that
// needs a live source (a persistent session, a scheduler row, the spend
// ledger) sits behind an `Option`/`live` field that is *absent* — never
// zero-filled — when that source was not consulted or knows nothing, and
// [`OrgChartLiveSources`] says which sources were consulted.
//
// Field names are camelCase and enum values kebab-case, like the other
// workspace endpoints. Request categories use the dotted spelling of
// [`RequestCategory::as_str`] (`spend.approve`), the authoritative wire form.

use ah_domain_types::QuestionAutomationMode;

/// How a workspace is operated (`workspace_template.autonomy_mode`).
///
/// The wire twin of `ah_org_context::AutonomyMode`, which this leaf crate
/// cannot name (`ah-org-context` depends on it); the projection builder maps
/// one to the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum OrgAutonomyMode {
    /// One human owner per department decides what the agents escalate.
    DepartmentOwner,
    /// Unattended: oracle consensus answers questions and a human is paged
    /// only when a spend circuit-breaker trips.
    ZeroHuman,
}

/// A role's (or person's) spend envelope, from `[org.spend]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SpendEnvelopeNode {
    /// `true` for `monthly-usd = "unlimited"`; `monthlyUsd` is then absent.
    pub unlimited: bool,
    /// The monthly cap in USD; absent when the envelope is unlimited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monthly_usd: Option<f64>,
}

/// One role of the topology (`[[org.roles]]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OrgRoleNode {
    /// The role id.
    pub id: String,
    /// Human-readable title: the applied template's title for the role, else
    /// the role's configured description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The department the role owns. `[[org.roles]]` has no such field; it is
    /// the applied template's tag for the role, so it is absent for a role the
    /// template does not declare and for a workspace with no template.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub department: Option<String>,
    /// The granted request categories, dotted (`task.create`), in vocabulary
    /// order. A `"*"` grant lists every category and sets `grantsAll`.
    pub grants: Vec<String>,
    /// The role grants every category (`"*"`).
    pub grants_all: bool,
    /// The role's `[org.spend]` envelope, if it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend_envelope: Option<SpendEnvelopeNode>,
    /// The role's accumulated spend in the current period and the share of
    /// its envelope it used, from the spend ledger. Absent when the ledger
    /// was not read (`liveSources.spendLedger` is `false`), never zero-filled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period_spend: Option<RoleSpendNode>,
}

/// A role's accumulated spend in the current period: the calendar month in
/// UTC, the period of its `[org.spend]` envelope. It is the `role` scope's
/// `monthly` rollup of the spend ledger (`spend_window_rollups`), the
/// ledger's priced spend at API-equivalent rates
/// (`specs/Spend-Circuit-Breakers.md` §"Database Tables").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RoleSpendNode {
    /// The role's spend this month, USD. `0` when the ledger was read and the
    /// role has spent nothing.
    pub spent_usd: f64,
    /// `spent / envelope * 100` (unrounded; a zero envelope reports `100`).
    /// Absent when the role has no envelope or an `unlimited` one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub envelope_used_percent: Option<f64>,
    /// `100 - envelopeUsedPercent`, floored at zero. Absent with
    /// `envelopeUsedPercent`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub envelope_remaining_percent: Option<f64>,
}

/// One person of the topology (`[[org.people]]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OrgPersonNode {
    /// The person id.
    pub id: String,
    /// Display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The role ids the person holds.
    pub roles: Vec<String>,
    /// The chat channels the person is bound on (`slack`, `telegram`, …), by
    /// name only: the handles are not part of the projection.
    pub channels: Vec<String>,
    /// The effective spend envelope (`OrgContext::spend_envelope`): the most
    /// permissive of the person's roles. Absent when none of the person's
    /// roles has one (no authority to approve spend).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend_envelope: Option<SpendEnvelopeNode>,
}

/// Where an escalation chain came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum EscalationChainSource {
    /// The category has its own `[org.escalation]` entry.
    Category,
    /// The category falls back to the `default` chain.
    Default,
}

/// The escalation chain that handles one request category (or the `default`
/// chain itself, `category = "default"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct EscalationChainProjection {
    /// A dotted request category, or `default`.
    pub category: String,
    /// Whether the chain is the category's own or the fallback.
    pub source: EscalationChainSource,
    /// The role ids to ask, in priority order (first reachable wins).
    pub roles: Vec<String>,
    /// The people holding those roles, de-duplicated, in priority order
    /// (`OrgContext::escalation_people`).
    pub people: Vec<String>,
}

/// The kind of a persistent agent session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum OracleKind {
    /// A persistent read-only oracle (`@coordinator`, `@spec-index`).
    Oracle,
    /// The workspace Manager Agent (`@fleet-manager`).
    Manager,
}

/// The lifecycle state of a live persistent session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum OracleSessionStatus {
    /// Working on a request.
    Active,
    /// Warm and waiting.
    Idle,
    /// Compacting its context.
    Compacting,
    /// Suspended; resumed on demand.
    Hibernated,
}

/// What a live session source reports about a persistent agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OracleLiveStatus {
    /// The session's lifecycle state.
    pub status: OracleSessionStatus,
    /// The session's id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The cursor of the last event the session consumed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_event_cursor: Option<String>,
    /// The fraction (0..=1) of forks served from the prompt cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_cache_hit_rate: Option<f64>,
}

/// A persistent agent the workspace declares: an oracle or the Manager Agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OracleHeartbeatNode {
    /// The agent's handle (`@coordinator`).
    pub name: String,
    /// Oracle or Manager Agent.
    pub kind: OracleKind,
    /// The agent is forked to vote under `question_automation.mode =
    /// "oracle-consensus"`.
    pub consensus_voter: bool,
    /// Why the agent is on the chart: `practice:<id>`, `schedule:<id>`,
    /// `trigger:<id>` or `question-automation:oracle-consensus`.
    pub declared_by: Vec<String>,
    /// The live session, when a session source was consulted and found one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<OracleLiveStatus>,
}

/// Whether a heartbeat is a schedule or an event trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum HeartbeatKind {
    /// A `[schedules.<id>]` cron entry.
    Schedule,
    /// A `[triggers.<id>]` event binding.
    Trigger,
}

/// The outcome of a heartbeat's latest run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum HeartbeatRunStatus {
    /// Finished successfully.
    Succeeded,
    /// Pending, provisioning or running.
    Running,
    /// Failed.
    Failed,
    /// A fire was missed and fell outside the misfire catch-up window.
    Misfired,
    /// Skipped for another reason (for example the concurrency policy).
    Skipped,
    /// Cancelled, or replaced by a newer fire.
    Cancelled,
}

/// What the scheduler reports about a heartbeat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct HeartbeatLiveStatus {
    /// The scheduled task is paused.
    pub paused: bool,
    /// When the latest run was due or started (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<String>,
    /// The latest run's outcome.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_status: Option<HeartbeatRunStatus>,
    /// When the next run is due (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run_at: Option<String>,
    /// The session the latest run reached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_session_id: Option<String>,
    /// The task the latest run created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_task_id: Option<String>,
}

/// One recurring heartbeat: a declared schedule or trigger binding, with its
/// live run state when a scheduler source was consulted and matched it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct DepartmentScheduleHeartbeat {
    /// The schedule or trigger id.
    pub id: String,
    /// Schedule or trigger.
    pub kind: HeartbeatKind,
    /// Human-readable title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The department served: the entry's own tag, else the owner role's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub department: Option<String>,
    /// The cron expression of a schedule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron: Option<String>,
    /// The source adapter of a trigger (`http-webhook`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// The delivery mode of a trigger (`per-event`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// What runs it (`@coordinator`, `@fleet-manager`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// The role accountable for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_role: Option<String>,
    /// The entry's `enabled` flag.
    pub enabled: bool,
    /// Run state from the scheduler; absent when none was consulted or none
    /// matched this entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<HeartbeatLiveStatus>,
}

/// The state of the spend circuit-breaker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum CircuitBreakerStateNode {
    /// No ceiling is configured: nothing can trip.
    Unlimited,
    /// A ceiling is configured, spend was observed and no ceiling is reached.
    Armed,
    /// A ceiling is reached (or the observation was untrustworthy): autonomous
    /// spend is blocked until a human acts.
    Tripped,
    /// A ceiling is configured but no spend reading was available, so whether
    /// it is armed or tripped cannot be told. Never read this as safe.
    Unobserved,
}

/// One spend window (daily or monthly) of the circuit-breaker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BreakerWindowStatus {
    /// The configured ceiling in USD; absent when the window has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ceiling_usd: Option<f64>,
    /// Spend observed in the window; absent when no reading was available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spent_usd: Option<f64>,
    /// `ceiling - spent` floored at zero; absent without both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_usd: Option<f64>,
    /// `spent / ceiling * 100`; absent without both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_percent: Option<f64>,
    /// The ceiling was reached; absent when it cannot be told.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exhausted: Option<bool>,
}

/// The workspace's spend circuit-breaker (`Workspace-Templates.md` "Hard
/// Circuit-Breakers"): ceilings from the configuration, spend from the ledger
/// when one was consulted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CircuitBreakerStatus {
    /// The breaker's state.
    pub state: CircuitBreakerStateNode,
    /// Whether a spend reading was available. `false` makes every `spentUsd`,
    /// `remainingUsd`, `usedPercent` and `exhausted` absent and the state
    /// `unobserved` (or `unlimited` when no ceiling is configured).
    pub spent_known: bool,
    /// The daily window.
    pub daily: BreakerWindowStatus,
    /// The monthly window.
    pub monthly: BreakerWindowStatus,
    /// The windows that reached their ceiling (`daily`, `monthly`).
    pub tripped_windows: Vec<String>,
    /// The supplied spend was negative or not finite and the breaker tripped
    /// fail-closed.
    pub invalid_observation: bool,
    /// Independent model families that must agree on an oracle-consensus
    /// answer or a promotion (`min_review_vendors`).
    pub min_consensus_vendors: u32,
    /// The role paged when the breaker trips.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub escalation_target_role: Option<String>,
    /// The people paged on a trip (`OrgContext::circuit_breaker_escalation_people`).
    pub escalation_people: Vec<String>,
}

/// Which live sources the projection consulted. `false` means the source was
/// not consulted (offline, or not built yet), so the matching `live` and spend
/// fields are absent for that reason and not because the source reported
/// nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OrgChartLiveSources {
    /// Scheduler rows and runs (`heartbeats[].live`).
    pub scheduled_tasks: bool,
    /// Persistent agent sessions (`oracles[].live`).
    pub oracle_sessions: bool,
    /// The spend ledger (`circuitBreaker` spend fields and
    /// `roles[].periodSpend`).
    pub spend_ledger: bool,
}

/// `GET /api/v1/workspaces/{id}/org-chart`: the workspace's organizational
/// topology, persistent agents, recurring heartbeats and circuit-breaker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceOrgChartResponse {
    /// The workspace's `ws_<ULID>` identity; absent for a projection of a
    /// local, not-yet-enrolled workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    /// The organization's display name (`[org] name`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_name: Option<String>,
    /// The applied Workspace Template (`workspace_template.name`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_name: Option<String>,
    /// The template's title, when its manifest could be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_title: Option<String>,
    /// How the workspace is operated.
    pub autonomy_mode: OrgAutonomyMode,
    /// Who answers blocking questions.
    pub question_automation: QuestionAutomationMode,
    /// The role topology, in configuration order.
    pub roles: Vec<OrgRoleNode>,
    /// The people, in configuration order.
    pub people: Vec<OrgPersonNode>,
    /// One chain per request category (vocabulary order) followed by
    /// `default`; empty when the workspace declares no `[org.escalation]`.
    pub escalation_chains: Vec<EscalationChainProjection>,
    /// The persistent agents the workspace declares.
    pub oracles: Vec<OracleHeartbeatNode>,
    /// The declared schedules (by id), then the triggers (by id).
    pub heartbeats: Vec<DepartmentScheduleHeartbeat>,
    /// The spend circuit-breaker.
    pub circuit_breaker: CircuitBreakerStatus,
    /// Which live sources were consulted.
    pub live_sources: OrgChartLiveSources,
}

// ---------------------------------------------------------------------------
// Workspace Template catalog (`GET /api/v1/extensions?category=workspace-template`)
// ---------------------------------------------------------------------------
//
// What the WebUI New Workspace template picker renders
// (`specs/Workspace-Templates.md` "WebUI Surface"). The entries are the
// templates' **manifest data**, as `ah workspace templates show --json` reads
// it: `${options.<key>}` references in a cron expression or a spend envelope
// are left as written, so a client can preview the effect of an override
// without a round trip. The authoritative validation and the configuration
// diff stay with `ah workspace init --template ... --dry-run`.

/// Where a Workspace Template Extension was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum ExtensionCatalogSource {
    /// Shipped in `ah-lib/extensions/`.
    BuiltIn,
    /// Installed in the Extension store (it shadows a built-in of its name).
    Installed,
}

/// One declared `[[options]]` entry of a template (`--set <key>=<value>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TemplateOptionNode {
    /// The option key.
    pub key: String,
    /// `string`, `bool`, `int`, `enum`, `secret-ref` or `duration`.
    #[serde(rename = "type")]
    pub option_type: String,
    /// Form label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Help text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The default, spelled as `--set` takes it (`true`, `2500`, `ask`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// The allowed values of an `enum` option.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enum_values: Vec<String>,
    /// The template does not resolve without a value.
    pub required: bool,
}

/// A directory the template scaffolds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TemplateDirectoryNode {
    /// Workspace-relative path.
    pub path: String,
    /// Whether a starter `README.md` is written when none exists.
    pub has_readme: bool,
}

/// A role the template contributes to `[org.roles]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TemplateRoleNode {
    /// The role id.
    pub id: String,
    /// Human-readable title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The department the role owns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub department: Option<String>,
    /// Granted request categories (dotted), or `*`.
    pub grants: Vec<String>,
    /// The monthly spend envelope as written in the manifest: a USD integer,
    /// `unlimited`, or a `${options.<key>}` reference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monthly_spend_usd: Option<String>,
}

/// A recurring heartbeat the template installs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TemplateScheduleNode {
    /// The schedule id.
    pub id: String,
    /// Human-readable title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The department served.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub department: Option<String>,
    /// The cron expression as written (may hold a `${options.<key>}`).
    pub cron: String,
    /// What runs it (`@coordinator`).
    pub target: String,
    /// The accountable role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_role: Option<String>,
}

/// An event trigger the template installs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TemplateTriggerNode {
    /// The trigger id.
    pub id: String,
    /// Human-readable title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The source adapter (`http-webhook`).
    pub source: String,
    /// The delivery mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// What handles the event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// The accountable role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_role: Option<String>,
}

/// One escalation chain of a template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TemplateEscalationNode {
    /// A dotted request category, or `default`.
    pub category: String,
    /// The role ids, in priority order.
    pub roles: Vec<String>,
}

/// A Workspace Template Extension (`categories = ["workspace-template"]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceTemplateExtension {
    /// The Extension name (`--template <name>`).
    pub name: String,
    /// Display title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Extension version.
    pub version: String,
    /// One-line description.
    pub description: String,
    /// The Extension's categories.
    pub categories: Vec<String>,
    /// Built in or installed.
    pub source: ExtensionCatalogSource,
    /// The operating model.
    pub autonomy_mode: OrgAutonomyMode,
    /// Practices the template enables.
    pub enabled_practices: Vec<String>,
    /// Connectors suggested for `--with`.
    pub recommended_connectors: Vec<String>,
    /// The `--set` options.
    pub options: Vec<TemplateOptionNode>,
    /// Directories scaffolded.
    pub directories: Vec<TemplateDirectoryNode>,
    /// Roles contributed.
    pub roles: Vec<TemplateRoleNode>,
    /// Escalation chains, sorted by category.
    pub escalation: Vec<TemplateEscalationNode>,
    /// Recurring heartbeats.
    pub schedules: Vec<TemplateScheduleNode>,
    /// Event triggers.
    pub triggers: Vec<TemplateTriggerNode>,
}

/// `GET /api/v1/extensions?category=workspace-template`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceTemplateCatalogResponse {
    /// The usable templates, sorted by name.
    pub extensions: Vec<WorkspaceTemplateExtension>,
    /// One line per Extension whose manifest could not be read (reported,
    /// never dropped).
    pub problems: Vec<String>,
}

/// Body of `POST /api/v1/workspaces/{id}/template`: the server-side counterpart
/// of `ah workspace init --template <NAME> [--set K=V]... [--with C]...
/// [--dry-run]` (`specs/Workspace-Templates.md` §"Server-Side Template Apply").
///
/// The request names no path: the workspace is the `{id}` in the URL and the
/// server resolves its checkout itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApplyWorkspaceTemplateRequest {
    /// The template Extension name (`--template`).
    pub template: String,
    /// Option overrides by key (`--set key=value`). A key is a declared option
    /// or `<practice>.<option>`; it must not contain `=`.
    #[serde(default)]
    pub overrides: std::collections::BTreeMap<String, String>,
    /// Connector Extensions to enable (`--with`), in order.
    #[serde(default)]
    pub connectors: Vec<String>,
    /// Compute and return the plan without writing anything (`--dry-run`).
    #[serde(default)]
    pub dry_run: bool,
}

/// Answer of `POST /api/v1/workspaces/{id}/template`: the document
/// `ah workspace init --template ... --json` prints, with the server's host
/// paths made workspace-relative.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ApplyWorkspaceTemplateResponse {
    /// Whether nothing was written because the request asked for a dry run.
    pub dry_run: bool,
    /// The `WorkspaceTemplatePlan` of `ah workspace init --json` (snake_case
    /// keys, exactly as the CLI prints them): the `.ah-workspace` action, every
    /// managed configuration key marked add / update / unchanged, roles,
    /// escalation, schedules, triggers, directories, connectors and setup
    /// hints. `root` is `.` and `configuration.path` is
    /// `.agents/workspace.toml`; no host path is returned.
    #[cfg_attr(feature = "utoipa", schema(value_type = Object))]
    pub plan: serde_json::Value,
    /// What the apply did (`marker_written`, `configuration_changed`,
    /// `directories_created`, `readmes_created`, as the CLI's `applied`);
    /// `null` for a dry run.
    #[cfg_attr(feature = "utoipa", schema(value_type = Option<Object>))]
    pub applied: Option<serde_json::Value>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_category_string_round_trips() {
        // The dotted names are the authoritative wire spelling; a round-trip of
        // all nine guards against a rename drifting from the spec table.
        let expected = [
            (RequestCategory::TaskCreate, "task.create"),
            (RequestCategory::TaskSteer, "task.steer"),
            (RequestCategory::FeedbackAnswer, "feedback.answer"),
            (RequestCategory::ProductDecision, "product.decision"),
            (RequestCategory::RequirementsChange, "requirements.change"),
            (RequestCategory::PublicationApprove, "publication.approve"),
            (RequestCategory::SpendApprove, "spend.approve"),
            (RequestCategory::LegalApprove, "legal.approve"),
            (RequestCategory::OrgChange, "org.change"),
        ];
        assert_eq!(RequestCategory::ALL.len(), expected.len());
        for (cat, s) in expected {
            assert_eq!(cat.as_str(), s);
            assert_eq!(RequestCategory::parse(s), Some(cat));
        }
    }

    #[test]
    fn wildcard_and_unknown_do_not_parse() {
        assert_eq!(RequestCategory::parse("*"), None);
        assert_eq!(RequestCategory::parse("task.destroy"), None);
        assert_eq!(RequestCategory::parse(""), None);
    }

    #[test]
    fn legal_approve_is_a_category_and_serializes_kebab_case() {
        assert_eq!(
            RequestCategory::parse("legal.approve"),
            Some(RequestCategory::LegalApprove)
        );
        assert_eq!(RequestCategory::LegalApprove.as_str(), "legal.approve");
        assert!(RequestCategory::ALL.contains(&RequestCategory::LegalApprove));
        let json = serde_json::to_string(&RequestCategory::LegalApprove).unwrap();
        assert_eq!(json, "\"legal-approve\"");
        let back: RequestCategory = serde_json::from_str(&json).unwrap();
        assert_eq!(back, RequestCategory::LegalApprove);
    }

    #[test]
    fn retired_draft_categories_are_not_in_the_vocabulary() {
        // Early Workspace-Templates drafts spelled these; the human-approved
        // resolution rewrote them onto `requirements.change` /
        // `publication.approve` rather than widening the vocabulary.
        for s in [
            "requirements.approve",
            "release.approve",
            "legal.change",
            "legal",
        ] {
            assert_eq!(RequestCategory::parse(s), None, "{s} must stay unknown");
        }
    }

    #[test]
    fn all_lists_each_category_once_and_matches_parse() {
        let mut seen = std::collections::BTreeSet::new();
        for cat in RequestCategory::ALL {
            assert!(seen.insert(cat), "duplicate {cat:?} in ALL");
            assert_eq!(RequestCategory::parse(cat.as_str()), Some(cat));
        }
        assert_eq!(seen.len(), 9);
    }

    /// The wire contract of `GET /api/v1/workspaces/{id}/org-chart`
    /// (`WorkspaceOrgChartResponse`): the complete role topology, the category
    /// escalation chains, spend utilization, the persistent oracle statuses and
    /// the scheduled-task heartbeats, in the documented camelCase / kebab-case
    /// spelling.
    ///
    /// This test pins the *contract* (what a client such as the WebUI or
    /// `ah workspace org-chart` can rely on). The server that fills it in is
    /// tested where it lives: the projection in `ah-org-context`
    /// (`org_chart::tests`) and the endpoint over a real server and database in
    /// `ah-rest-server`
    /// (`tests/workspace_org_chart.rs::test_get_workspace_org_chart_endpoint_projects_roles_escalation_and_heartbeats`).
    /// No mocks: the JSON below is the document a client receives.
    #[test]
    fn test_workspace_org_chart_endpoint_projects_roles_escalation_and_heartbeats() {
        let wire = serde_json::json!({
            "workspaceId": "ws_01JABCDEFGHJKMNPQRSTVWXYZ0",
            "orgName": "Acme",
            "templateName": "zero-human-company",
            "templateTitle": "Zero-Human Company",
            "autonomyMode": "zero-human",
            "questionAutomation": "oracle-consensus",
            "roles": [
                {
                    "id": "autonomous_governor",
                    "title": "Autonomous Governor",
                    "department": "governance",
                    "grants": ["task.create", "task.steer", "spend.approve"],
                    "grantsAll": false,
                    "spendEnvelope": { "unlimited": false, "monthlyUsd": 2500.0 },
                    "periodSpend": {
                        "spentUsd": 500.0, "envelopeUsedPercent": 20.0,
                        "envelopeRemainingPercent": 80.0
                    }
                },
                {
                    "id": "human_trustee",
                    "grants": [
                        "task.create", "task.steer", "feedback.answer", "product.decision",
                        "requirements.change", "publication.approve", "spend.approve",
                        "legal.approve", "org.change"
                    ],
                    "grantsAll": true,
                    "spendEnvelope": { "unlimited": true },
                    "periodSpend": { "spentUsd": 0.0 }
                }
            ],
            "people": [
                {
                    "id": "ada",
                    "name": "Ada",
                    "roles": ["human_trustee"],
                    "channels": ["slack", "telegram"],
                    "spendEnvelope": { "unlimited": true }
                },
                { "id": "bot", "roles": ["autonomous_governor"], "channels": [] }
            ],
            "escalationChains": [
                {
                    "category": "spend.approve",
                    "source": "category",
                    "roles": ["autonomous_governor", "human_trustee"],
                    "people": ["bot", "ada"]
                },
                {
                    "category": "legal.approve",
                    "source": "default",
                    "roles": ["human_trustee"],
                    "people": ["ada"]
                }
            ],
            "oracles": [
                {
                    "name": "@coordinator",
                    "kind": "oracle",
                    "consensusVoter": true,
                    "declaredBy": ["practice:workspace-coordinator"],
                    "live": {
                        "status": "idle",
                        "sessionId": "s1",
                        "lastEventCursor": "c42",
                        "forkCacheHitRate": 0.75
                    }
                },
                {
                    "name": "@fleet-manager",
                    "kind": "manager",
                    "consensusVoter": false,
                    "declaredBy": ["schedule:autonomous-goal-dispatch"]
                }
            ],
            "heartbeats": [
                {
                    "id": "hourly-spend-and-policy-watchdog",
                    "kind": "schedule",
                    "title": "Spend and policy watchdog",
                    "department": "governance",
                    "cron": "0 * * * *",
                    "target": "@coordinator",
                    "ownerRole": "autonomous_governor",
                    "enabled": true,
                    "live": {
                        "paused": false,
                        "lastRunAt": "2026-11-05T08:00:00Z",
                        "lastRunStatus": "succeeded",
                        "nextRunAt": "2026-11-05T09:00:00Z",
                        "latestTaskId": "task-7"
                    }
                },
                {
                    "id": "issue-and-pr-webhook-triage",
                    "kind": "trigger",
                    "source": "http-webhook",
                    "mode": "per-event",
                    "enabled": true
                }
            ],
            "circuitBreaker": {
                "state": "armed",
                "spentKnown": true,
                "daily": {
                    "ceilingUsd": 100.0, "spentUsd": 25.0, "remainingUsd": 75.0,
                    "usedPercent": 25.0, "exhausted": false
                },
                "monthly": {
                    "ceilingUsd": 2500.0, "spentUsd": 500.0, "remainingUsd": 2000.0,
                    "usedPercent": 20.0, "exhausted": false
                },
                "trippedWindows": [],
                "invalidObservation": false,
                "minConsensusVendors": 3,
                "escalationTargetRole": "human_trustee",
                "escalationPeople": ["ada"]
            },
            "liveSources": {
                "scheduledTasks": true,
                "oracleSessions": true,
                "spendLedger": true
            }
        });

        // The document parses into the contract type, and the type writes the
        // same document back: no field is renamed, dropped or invented.
        let chart: WorkspaceOrgChartResponse =
            serde_json::from_value(wire.clone()).expect("the documented wire shape parses");
        assert_eq!(serde_json::to_value(&chart).expect("serializes"), wire);

        // Role topology: wildcard roles list every dotted category, department
        // tags and spend envelopes are carried.
        assert_eq!(chart.autonomy_mode, OrgAutonomyMode::ZeroHuman);
        assert_eq!(chart.roles.len(), 2);
        assert_eq!(chart.roles[0].department.as_deref(), Some("governance"));
        assert!(chart.roles[1].grants_all);
        assert_eq!(chart.roles[1].grants.len(), RequestCategory::ALL.len());
        for grant in &chart.roles[1].grants {
            assert!(
                RequestCategory::parse(grant).is_some(),
                "{grant} is a category"
            );
        }
        assert!(chart.roles[1].spend_envelope.as_ref().expect("envelope").unlimited);
        // Escalation chains name roles and the people holding them, and say
        // whether the chain is the category's own.
        assert_eq!(
            chart.escalation_chains[0].source,
            EscalationChainSource::Category
        );
        assert_eq!(
            chart.escalation_chains[1].source,
            EscalationChainSource::Default
        );
        // Oracles and heartbeats carry live state only when a source reported.
        assert_eq!(
            chart.oracles[0].live.as_ref().expect("live").status,
            OracleSessionStatus::Idle
        );
        assert!(chart.oracles[1].live.is_none());
        assert_eq!(chart.oracles[1].kind, OracleKind::Manager);
        assert_eq!(
            chart.heartbeats[0].live.as_ref().expect("live").last_run_status,
            Some(HeartbeatRunStatus::Succeeded)
        );
        assert_eq!(chart.heartbeats[1].kind, HeartbeatKind::Trigger);
        assert!(chart.heartbeats[1].cron.is_none() && chart.heartbeats[1].live.is_none());
        // Spend utilization.
        assert_eq!(chart.circuit_breaker.state, CircuitBreakerStateNode::Armed);
        assert_eq!(chart.circuit_breaker.daily.used_percent, Some(25.0));
        assert_eq!(chart.circuit_breaker.monthly.remaining_usd, Some(2000.0));
        // Per-role spend: a role with an envelope carries its share used and
        // left; an unlimited role carries its spend only.
        let governor = chart.roles[0].period_spend.as_ref().expect("period spend");
        assert_eq!(governor.envelope_remaining_percent, Some(80.0));
        let trustee = chart.roles[1].period_spend.as_ref().expect("period spend");
        assert_eq!(
            (trustee.spent_usd, trustee.envelope_used_percent),
            (0.0, None)
        );
        let mut unread_role = chart.roles[1].clone();
        unread_role.period_spend = None;
        assert!(
            serde_json::to_value(&unread_role)
                .expect("serializes")
                .get("periodSpend")
                .is_none(),
            "a role whose spend was not read omits it"
        );

        // Absent is absent: a breaker whose spend was not read omits every
        // spend field (it is never zero-filled) and says the spend is unknown.
        let unread = CircuitBreakerStatus {
            state: CircuitBreakerStateNode::Unobserved,
            spent_known: false,
            daily: BreakerWindowStatus {
                ceiling_usd: Some(100.0),
                spent_usd: None,
                remaining_usd: None,
                used_percent: None,
                exhausted: None,
            },
            monthly: BreakerWindowStatus {
                ceiling_usd: None,
                spent_usd: None,
                remaining_usd: None,
                used_percent: None,
                exhausted: None,
            },
            tripped_windows: Vec::new(),
            invalid_observation: false,
            min_consensus_vendors: 1,
            escalation_target_role: None,
            escalation_people: Vec::new(),
        };
        let unread = serde_json::to_value(&unread).expect("serializes");
        assert_eq!(unread["state"], "unobserved");
        assert_eq!(unread["spentKnown"], false);
        assert_eq!(unread["daily"], serde_json::json!({ "ceilingUsd": 100.0 }));
        assert_eq!(unread["monthly"], serde_json::json!({}));

        // Negative controls: the enums are closed vocabularies.
        let mut bad = wire.clone();
        bad["autonomyMode"] = serde_json::json!("autonomous");
        assert!(serde_json::from_value::<WorkspaceOrgChartResponse>(bad).is_err());
        let mut bad = wire.clone();
        bad["heartbeats"][0]["live"]["lastRunStatus"] = serde_json::json!("exploded");
        assert!(serde_json::from_value::<WorkspaceOrgChartResponse>(bad).is_err());
        let mut bad = wire.clone();
        bad["circuitBreaker"]["state"] = serde_json::json!("safe");
        assert!(serde_json::from_value::<WorkspaceOrgChartResponse>(bad).is_err());
        // The default live-sources value reports nothing consulted.
        assert_eq!(
            serde_json::to_value(OrgChartLiveSources::default()).expect("serializes"),
            serde_json::json!({
                "scheduledTasks": false, "oracleSessions": false, "spendLedger": false
            })
        );
    }

    /// The OpenAPI document the contract crate generates describes all seven
    /// named projection types and the per-role spend.
    #[cfg(feature = "utoipa")]
    #[test]
    fn org_chart_types_are_in_the_generated_openapi_schema() {
        let schema = crate::openapi_schema();
        let components = schema.components.expect("components");
        for name in [
            "WorkspaceOrgChartResponse",
            "OrgRoleNode",
            "OrgPersonNode",
            "EscalationChainProjection",
            "OracleHeartbeatNode",
            "DepartmentScheduleHeartbeat",
            "CircuitBreakerStatus",
            "RoleSpendNode",
        ] {
            assert!(
                components.schemas.contains_key(name),
                "{name} missing from the OpenAPI schema"
            );
        }
    }

    /// The Workspace Template catalog (`GET /api/v1/extensions?category=workspace-template`)
    /// types are published too.
    #[cfg(feature = "utoipa")]
    #[test]
    fn workspace_template_catalog_types_are_in_the_generated_openapi_schema() {
        let schema = crate::openapi_schema();
        let components = schema.components.expect("components");
        for name in [
            "WorkspaceTemplateCatalogResponse",
            "WorkspaceTemplateExtension",
            "TemplateOptionNode",
            "TemplateDirectoryNode",
            "TemplateRoleNode",
            "TemplateScheduleNode",
            "TemplateTriggerNode",
            "TemplateEscalationNode",
            "ExtensionCatalogSource",
        ] {
            assert!(
                components.schemas.contains_key(name),
                "{name} missing from the OpenAPI schema"
            );
        }
    }

    /// The wire spelling of the catalog: camelCase fields, kebab-case enums,
    /// `type` for an option's type, and absent optional fields omitted. No mocks:
    /// the JSON below is the document a client receives.
    #[test]
    fn workspace_template_catalog_wire_shape_round_trips() {
        let wire = serde_json::json!({
            "extensions": [{
                "name": "solo-full-company",
                "version": "1.0.0",
                "description": "d",
                "categories": ["workspace-template"],
                "source": "built-in",
                "autonomyMode": "department-owner",
                "enabledPractices": ["workspace-coordinator"],
                "recommendedConnectors": ["stripe-finance"],
                "options": [{
                    "key": "monthly_spend_cap_usd", "type": "int",
                    "default": "2500", "required": false
                }],
                "directories": [{ "path": "specs", "hasReadme": true }],
                "roles": [{
                    "id": "finance_lead", "grants": ["spend.approve"],
                    "monthlySpendUsd": "${options.monthly_spend_cap_usd}"
                }],
                "escalation": [{ "category": "spend.approve", "roles": ["finance_lead"] }],
                "schedules": [{
                    "id": "briefing", "cron": "0 8 * * *", "target": "@coordinator"
                }],
                "triggers": [{ "id": "triage", "source": "http-webhook" }]
            }],
            "problems": []
        });
        let parsed: WorkspaceTemplateCatalogResponse =
            serde_json::from_value(wire.clone()).expect("parses");
        assert_eq!(parsed.extensions[0].source, ExtensionCatalogSource::BuiltIn);
        assert_eq!(
            parsed.extensions[0].autonomy_mode,
            OrgAutonomyMode::DepartmentOwner
        );
        assert_eq!(parsed.extensions[0].options[0].option_type, "int");
        assert_eq!(serde_json::to_value(&parsed).expect("serializes"), wire);
    }

    /// The server-side template apply (`POST /api/v1/workspaces/{id}/template`)
    /// request and response keep their documented wire shape: camelCase fields,
    /// optional `overrides` / `connectors` / `dryRun`, unknown fields (a `path`)
    /// refused, and the response's `plan` / `applied` carried verbatim.
    #[test]
    fn apply_workspace_template_wire_shape_round_trips_and_refuses_paths() {
        let minimal: ApplyWorkspaceTemplateRequest =
            serde_json::from_value(serde_json::json!({ "template": "solo-full-company" }))
                .expect("a template name alone is a request");
        assert!(minimal.overrides.is_empty() && minimal.connectors.is_empty() && !minimal.dry_run);

        let full = serde_json::json!({
            "template": "finance-and-legal",
            "overrides": { "monthly_spend_cap_usd": "1000" },
            "connectors": ["stripe-finance"],
            "dryRun": true
        });
        let parsed: ApplyWorkspaceTemplateRequest =
            serde_json::from_value(full.clone()).expect("parses");
        assert_eq!(parsed.overrides["monthly_spend_cap_usd"], "1000");
        assert!(parsed.dry_run);
        assert_eq!(serde_json::to_value(&parsed).expect("serializes"), full);

        // The request cannot name a path: unknown fields are refused.
        for field in ["path", "root", "workspace"] {
            let mut with_path = full.clone();
            with_path[field] = serde_json::json!("/etc");
            assert!(
                serde_json::from_value::<ApplyWorkspaceTemplateRequest>(with_path).is_err(),
                "{field} must be refused"
            );
        }

        let wire = serde_json::json!({
            "dryRun": false,
            "plan": { "root": ".", "hints": [] },
            "applied": { "configuration_changed": true }
        });
        let response: ApplyWorkspaceTemplateResponse =
            serde_json::from_value(wire.clone()).expect("parses");
        assert_eq!(response.plan["root"], ".");
        assert_eq!(serde_json::to_value(&response).expect("serializes"), wire);
        let dry: ApplyWorkspaceTemplateResponse = serde_json::from_value(
            serde_json::json!({ "dryRun": true, "plan": {}, "applied": null }),
        )
        .expect("a dry run has no applied report");
        assert!(dry.applied.is_none());
    }

    /// The apply types are published in the generated OpenAPI schema.
    #[cfg(feature = "utoipa")]
    #[test]
    fn apply_workspace_template_types_are_in_the_generated_openapi_schema() {
        let schema = crate::openapi_schema();
        let components = schema.components.expect("components");
        for name in [
            "ApplyWorkspaceTemplateRequest",
            "ApplyWorkspaceTemplateResponse",
        ] {
            assert!(
                components.schemas.contains_key(name),
                "{name} missing from the OpenAPI schema"
            );
        }
    }
}
