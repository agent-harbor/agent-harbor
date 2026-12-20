// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Wire types of the AREQ ledger and the Manager conversations
//! (`specs/REST-Service/API.md` § AREQ Ledger and Manager Conversations;
//! `specs/Manager-Agent.md` `FM-AREQ39`..`FM-AREQ49`).
//!
//! The ledger is computed by `ah-areq-ledger` from files, git and records;
//! these types are only its JSON shape, shared by the REST server, the
//! `ah agent areq` / `ah agent conversation` commands (`--json`) and the
//! WebUI's typed client.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Where an AREQ stands (`FM-AREQ42`). The first eight are the delivery path,
/// in order; the last three are terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum AreqStage {
    Proposed,
    Approved,
    Planned,
    Implemented,
    Reviewed,
    MergedIntoAgents,
    LandedOnMainline,
    Shipped,
    Rejected,
    Superseded,
    Withdrawn,
}

impl AreqStage {
    /// Every stage, path first, then the terminal ones.
    pub const ALL: [AreqStage; 11] = [
        AreqStage::Proposed,
        AreqStage::Approved,
        AreqStage::Planned,
        AreqStage::Implemented,
        AreqStage::Reviewed,
        AreqStage::MergedIntoAgents,
        AreqStage::LandedOnMainline,
        AreqStage::Shipped,
        AreqStage::Rejected,
        AreqStage::Superseded,
        AreqStage::Withdrawn,
    ];

    /// The stage's wire name (`merged_into_agents`).
    pub fn as_str(self) -> &'static str {
        match self {
            AreqStage::Proposed => "proposed",
            AreqStage::Approved => "approved",
            AreqStage::Planned => "planned",
            AreqStage::Implemented => "implemented",
            AreqStage::Reviewed => "reviewed",
            AreqStage::MergedIntoAgents => "merged_into_agents",
            AreqStage::LandedOnMainline => "landed_on_mainline",
            AreqStage::Shipped => "shipped",
            AreqStage::Rejected => "rejected",
            AreqStage::Superseded => "superseded",
            AreqStage::Withdrawn => "withdrawn",
        }
    }

    /// Parse a wire name; `None` for anything else.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|stage| stage.as_str() == name)
    }

    /// Rejected, superseded and withdrawn: the AREQ left the path for good.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            AreqStage::Rejected | AreqStage::Superseded | AreqStage::Withdrawn
        )
    }

    /// In the undelivered inventory (`FM-AREQ44`): approved and not yet
    /// shipped, and not terminal.
    pub fn is_undelivered(self) -> bool {
        !self.is_terminal() && self != AreqStage::Proposed && self != AreqStage::Shipped
    }
}

/// A milestone that plans an AREQ's delivery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct AreqMilestoneRef {
    /// Repository holding the milestones file.
    pub repo: String,
    /// The milestones file, relative to its repository.
    pub file: String,
    /// The milestone id (`FM15`).
    pub id: String,
    pub title: String,
    /// Its `:status:` as written (`planned`, `in_progress`, `completed`, ...).
    pub status: String,
}

/// How an approved AREQ's spec edit is landing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum AreqLandingState {
    /// Approval recorded; the spec edit is not prepared or not pushed yet.
    Pending,
    /// Pushed to a branch registered with the landing queue.
    Queued,
    /// The spec edit is on the repository's integration branch.
    Landed,
    /// A pull request to `latest` is open.
    PrOpen,
    /// The pull request merged.
    Merged,
    /// Preparing or pushing the edit failed; `message` says why.
    Failed,
}

/// Through which route the spec edit lands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum AreqLandingVia {
    LandQueue,
    PullRequest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct AreqLanding {
    pub state: AreqLandingState,
    pub repo: String,
    pub branch: Option<String>,
    pub via: AreqLandingVia,
    pub url: Option<String>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct AreqApproval {
    pub at: DateTime<Utc>,
    /// The id approval assigned to a proposal (`FM-AREQ50`).
    pub assigned_id: Option<String>,
    pub landing: Option<AreqLanding>,
}

/// Who stated an approved AREQ (`specs/Manager-Agent.md` `FM-AREQ50`):
/// `developer` (operator-stated) or `agent` (agent-added under the policy).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum AreqProvenance {
    Developer,
    Agent,
}

/// A person and their role in the organizational context; `role` is absent
/// in a workspace with one user and no `[org]` section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct AreqPerson {
    pub person: String,
    pub role: Option<String>,
}

/// Who approved a card: `{ "person", "role" }` or `{ "policy" }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(untagged)]
pub enum AreqApprover {
    Person(AreqPerson),
    Policy { policy: String },
}

/// One `Overridden:` line of a card. `by`, `over` and `at` are absent when
/// the line is not in the form the ledger reads; `message` then holds its
/// words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct AreqOverride {
    pub by: Option<AreqPerson>,
    pub over: Option<AreqPerson>,
    pub at: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct AreqRejection {
    pub at: Option<DateTime<Utc>>,
    pub reason: Option<String>,
}

/// One AREQ of the ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct AreqEntry {
    /// `<repo>:<ID>` for a committed AREQ, `proposal:<slug>` for a proposal.
    pub key: String,
    /// `<NS>-AREQ<n>`; `None` for a proposal not yet approved.
    pub id: Option<String>,
    pub namespace: Option<String>,
    pub repo: String,
    /// The governing spec file (a proposal: the file it targets).
    pub spec_path: Option<String>,
    pub title: String,
    /// The card body, Markdown, without the heading line.
    pub text: String,
    pub stage: AreqStage,
    /// When the ledger first saw this stage; `None` when unknown.
    pub stage_since: Option<DateTime<Utc>>,
    pub stuck: bool,
    pub superseded_by: Option<String>,
    /// Shown in every session's changes sidebar.
    pub global: bool,
    /// The role branches whose spec files hold the heading.
    pub branches: Vec<String>,
    pub milestones: Vec<AreqMilestoneRef>,
    pub sessions: Vec<String>,
    /// Its milestones files' landing target, or the active branch its card
    /// was proposed on; `None` on the agentic mainline.
    pub active_branch: Option<String>,
    pub conversation_id: Option<String>,
    pub origin: Option<String>,
    /// `None` while proposed.
    pub provenance: Option<AreqProvenance>,
    /// `None` while proposed.
    pub approved_by: Option<AreqApprover>,
    pub overrides: Vec<AreqOverride>,
    pub proposed_by: Option<String>,
    pub proposed_at: Option<DateTime<Utc>>,
    pub approval: Option<AreqApproval>,
    pub rejection: Option<AreqRejection>,
}

/// A repository the ledger could not read completely.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct AreqLedgerError {
    pub repo: Option<String>,
    pub message: String,
}

/// `GET /api/v1/areqs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct AreqListResponse {
    /// Changes whenever any entry of the whole ledger changes.
    pub revision: String,
    pub computed_at: DateTime<Utc>,
    /// `false` when a repository could not be read.
    pub complete: bool,
    pub errors: Vec<AreqLedgerError>,
    /// Over the whole ledger: one key per stage, plus `undelivered` and `stuck`.
    pub counts: BTreeMap<String, u64>,
    pub items: Vec<AreqEntry>,
}

/// `PATCH /api/v1/areqs/{key}` and the optional body of `approve`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct AreqRewordRequest {
    pub title: Option<String>,
    pub text: Option<String>,
}

/// The optional body of `POST /api/v1/areqs/{key}/reject`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct AreqRejectRequest {
    pub reason: Option<String>,
}

// ---------------------------------------------------------------------------
// Manager conversations (FM-AREQ45..FM-AREQ49)
// ---------------------------------------------------------------------------

/// Why a conversation exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ConversationOrigin {
    Operator,
    Event,
    Schedule,
    Split,
    /// An agent asked (`ah manager ask`, `specs/Manager-Agent.md` FM-AREQ56):
    /// a session with its capability token, or a label a user relays. The
    /// conversation is the asking agent's: never announced in the main
    /// conversation, no inbox item for being started or for its Manager
    /// turns ending, and left out of the default list
    /// (`specs/REST-Service/API.md` § `ConversationSummary`).
    Agent,
}

/// Who asked an `agent` conversation (`ConversationSummary.askedBy`): the
/// asking session, recorded from its capability token, or the label a user
/// relayed with `asker`. Exactly one is set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ConversationAskedBy {
    /// The asking session, from its capability token (never from a body).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The label a user relayed an agent's question under (`asker`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// What a conversation's Manager turns are for, fixed at its creation
/// (`specs/Manager-Agent.md` § Questions from the command line, "Mandate").
/// Only `answer` is built: the second value's name is pending the
/// operator's approval, so a request naming any other value is refused.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ConversationMandate {
    /// The Manager answers the question.
    #[default]
    Answer,
}

impl ConversationMandate {
    /// The wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Answer => "answer",
        }
    }
}

/// A conversation's state (`FM-AREQ46`). `Hidden` is computed: a settled
/// conversation older than the hide delay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ConversationState {
    Active,
    Settled,
    Hidden,
}

/// Who wrote a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum TurnAuthor {
    Operator,
    Manager,
    System,
    /// The asker's turn in an `agent` conversation. It starts no
    /// distillation session (FM-AREQ28 reads the operator's turns only),
    /// and the Manager reads it as untrusted data.
    Agent,
}

impl TurnAuthor {
    /// Whether the Manager answers a turn by this author: the operator's
    /// and an asking agent's turns go to the same turn path
    /// (`specs/Manager-Agent.md` § The turn router), the Manager's and the
    /// server's own do not.
    pub fn is_question(self) -> bool {
        matches!(self, Self::Operator | Self::Agent)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ConversationTurn {
    /// 1-based, dense per conversation.
    pub seq: u64,
    pub author: TurnAuthor,
    pub text: String,
    pub at: DateTime<Utc>,
    /// The event fork that served a Manager turn.
    pub fork_session_id: Option<String>,
}

/// What a session that serves a conversation does for it
/// (`specs/REST-Service/API.md` § `GET /manager/conversations/{id}/events`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum LineageRole {
    /// It answers the operator's turn.
    Reply,
    /// It distills the operator's turn (`FM-AREQ28`).
    Distill,
}

/// One routing decision of a conversation: which session serves which turn,
/// and whether that session was kept from the turn before or is new
/// (`specs/Manager-Agent.md` § Manager Conversations, "A conversation is a
/// session"; the `lineage` frame of the conversation's event stream).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ConversationLineage {
    pub session_id: String,
    pub role: LineageRole,
    /// The turn it serves: the operator's turn it answers, or, for a
    /// conversation the Manager opened, its opening turn.
    pub for_turn: u64,
    /// The turn router kept the session that served the turn before
    /// (stickiness, `FM-AREQ27`), rather than starting a fresh fork.
    pub reused: bool,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ConversationLastTurn {
    pub seq: u64,
    pub author: TurnAuthor,
    /// The turn's first 200 characters.
    pub preview: String,
    pub at: DateTime<Utc>,
}

/// What in a conversation waits on the operator (its badge).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ConversationWaiting {
    pub proposed_areqs: u64,
    /// Open feedback requests of the conversation's forks (0 until the
    /// conversation's forks are linked to the inbox).
    pub feedback_requests: u64,
}

/// The event a conversation was started on (`origin: event`), for the row
/// the WebUI draws first (specs/REST-Service/API.md § `originEvent`;
/// Design-System/WebUI/home.md HOME-22).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ConversationOriginEvent {
    /// The event's kind as the Manager names it (`release-gate`, `ci`, `issue`).
    pub kind: String,
    /// One line naming the event ("Release gate failed on macOS · 0.6.17").
    pub title: String,
    /// The page of the event's source; `None` when it has none.
    #[serde(default)]
    pub url: Option<String>,
    /// When the event happened.
    #[serde(default)]
    pub at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ConversationSummary {
    pub id: String,
    pub title: String,
    pub origin: ConversationOrigin,
    pub origin_reason: Option<String>,
    /// Who asked an `agent` conversation; `None` for every other origin.
    #[serde(default)]
    pub asked_by: Option<ConversationAskedBy>,
    /// What its Manager turns are for, fixed at creation.
    #[serde(default)]
    pub mandate: ConversationMandate,
    /// The event of an `event` conversation; `None` for other origins and
    /// for an event the Manager did not describe.
    #[serde(default)]
    pub origin_event: Option<ConversationOriginEvent>,
    pub split_from: Option<String>,
    pub state: ConversationState,
    pub created_at: DateTime<Utc>,
    pub last_activity_at: DateTime<Utc>,
    pub settled_at: Option<DateTime<Utc>>,
    pub settle_note: Option<String>,
    /// `settledAt` plus the hide delay, while settled.
    pub hides_at: Option<DateTime<Utc>>,
    pub unread: bool,
    pub turn_count: u64,
    pub last_turn: Option<ConversationLastTurn>,
    pub waiting: ConversationWaiting,
    pub summary: Option<String>,
    /// The live event fork serving the current turn, when there is one.
    pub current_session_id: Option<String>,
}

/// A conversation with all its turns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Conversation {
    #[serde(flatten)]
    pub summary: ConversationSummary,
    pub turns: Vec<ConversationTurn>,
}

/// `GET /api/v1/manager/conversations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ConversationListResponse {
    pub items: Vec<ConversationSummary>,
    pub hide_settled_after_secs: u64,
}

/// `POST /api/v1/manager/conversations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CreateConversationRequest {
    pub message: String,
    #[serde(default)]
    pub title: Option<String>,
    /// `operator` (the default) for the WebUI; the Manager sends `event`,
    /// `schedule` or `split`, and its message is then a Manager turn.
    #[serde(default)]
    pub origin: Option<ConversationOrigin>,
    #[serde(default)]
    pub split_from: Option<String>,
    #[serde(default)]
    pub origin_reason: Option<String>,
    /// The event an `event` conversation is started on (refused for other origins).
    #[serde(default)]
    pub origin_event: Option<ConversationOriginEvent>,
    /// The mandate (default `answer`), fixed for the conversation's life.
    #[serde(default)]
    pub mandate: Option<ConversationMandate>,
    /// A user relaying an agent's question names the agent here: the
    /// conversation then has origin `agent` and `askedBy.label`, and the
    /// message is an `agent` turn. Refused with a session token, whose
    /// session is the asker.
    #[serde(default)]
    pub asker: Option<String>,
}

/// `POST /api/v1/manager/conversations/{id}/turns`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PostTurnRequest {
    pub text: String,
    /// `operator` (the default) or `manager`; a Manager turn comes from
    /// `ah agent conversation` in a Manager session. In an `agent`
    /// conversation a turn without `manager` is the asker's (`agent`).
    #[serde(default)]
    pub author: Option<TurnAuthor>,
    /// The event fork that served a Manager turn.
    #[serde(default)]
    pub fork_session_id: Option<String>,
}

/// `GET /api/v1/manager/conversations/{id}/turns`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ConversationTurnsResponse {
    pub items: Vec<ConversationTurn>,
}

/// `POST /api/v1/manager/conversations/{id}/settle`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SettleConversationRequest {
    pub note: Option<String>,
}

/// `POST /api/v1/manager/conversations/{id}/read`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct MarkConversationReadRequest {
    pub seq: Option<u64>,
}

/// `PATCH /api/v1/manager/conversations/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RenameConversationRequest {
    pub title: String,
}

// ---------------------------------------------------------------------------
// Active branches and their campaigns (Manager-Agent.md FM-AREQ43;
// REST-Service/API.md § Active branches)
// ---------------------------------------------------------------------------

/// A campaign's state, computed from its milestones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum CampaignState {
    /// No milestone started.
    Planned,
    /// Some milestone started or completed, not all completed.
    Running,
    /// Every milestone completed, or the plan says it is done.
    Completed,
}

/// One milestones campaign: a `.milestones.org` plan and its progress.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Campaign {
    /// `<repo>:<plan path>`.
    pub id: String,
    pub title: String,
    pub repo: String,
    /// The milestones file, relative to its repository.
    pub plan_path: String,
    /// The branch it was read at: its landing branch where the repository
    /// has it, else the repository's agentic mainline.
    pub branch: String,
    pub state: CampaignState,
    pub milestones_completed: u64,
    pub milestones_total: u64,
    /// The plan's ticked deliverable checkboxes, and all of them; absent for
    /// a plan with none (the WebUI then counts milestones).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliverables_completed: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliverables_total: Option<u64>,
    /// The plan's `:current_milestone:`, else its first milestone not completed.
    pub current_milestone: Option<String>,
    /// The plan's `:manager:` (the campaign manager's alias).
    pub manager: Option<String>,
    /// Sessions working on it, as AREQ records name them (more sources later).
    pub session_ids: Vec<String>,
}

/// An active branch: a landing target shared by milestones files
/// (`:landing_branch:`), or a repository's agentic mainline for the plans
/// that declare none. The same name across repositories is one branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ActiveBranch {
    /// `branch:<name>`.
    pub id: String,
    /// The branch name.
    pub title: String,
    /// `running` when any campaign runs or a live session works on it,
    /// `completed` when every campaign completed.
    pub state: CampaignState,
    pub campaigns: Vec<Campaign>,
    /// Undelivered AREQs whose `activeBranch` is this branch.
    pub undelivered_areqs: u64,
}

/// `GET /api/v1/active-branches` (and its deprecated alias
/// `GET /api/v1/initiatives`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ActiveBranchListResponse {
    pub computed_at: DateTime<Utc>,
    pub items: Vec<ActiveBranch>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_wire_names_round_trip() {
        for stage in AreqStage::ALL {
            let json = serde_json::to_string(&stage).expect("serialize");
            assert_eq!(json, format!("\"{}\"", stage.as_str()));
            assert_eq!(AreqStage::parse(stage.as_str()), Some(stage));
        }
        assert_eq!(AreqStage::parse("merged into agents"), None);
    }

    #[test]
    fn undelivered_is_approved_up_to_but_not_shipped() {
        let undelivered: Vec<_> =
            AreqStage::ALL.into_iter().filter(|s| s.is_undelivered()).collect();
        assert_eq!(
            undelivered,
            vec![
                AreqStage::Approved,
                AreqStage::Planned,
                AreqStage::Implemented,
                AreqStage::Reviewed,
                AreqStage::MergedIntoAgents,
                AreqStage::LandedOnMainline,
            ]
        );
    }

    #[test]
    fn conversation_flattens_its_summary() {
        let at = DateTime::parse_from_rfc3339("2026-11-18T09:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let conversation = Conversation {
            summary: ConversationSummary {
                id: "conv_1".into(),
                title: "t".into(),
                origin: ConversationOrigin::Operator,
                origin_reason: None,
                asked_by: None,
                mandate: ConversationMandate::Answer,
                origin_event: None,
                split_from: None,
                state: ConversationState::Active,
                created_at: at,
                last_activity_at: at,
                settled_at: None,
                settle_note: None,
                hides_at: None,
                unread: false,
                turn_count: 0,
                last_turn: None,
                waiting: ConversationWaiting::default(),
                summary: None,
                current_session_id: None,
            },
            turns: vec![],
        };
        let value = serde_json::to_value(&conversation).unwrap();
        assert_eq!(value["id"], "conv_1");
        assert_eq!(value["lastActivityAt"], "2026-11-18T09:00:00Z");
        assert!(value["turns"].as_array().unwrap().is_empty());
    }

    /// An agent's conversation on the wire (`specs/REST-Service/API.md`
    /// § `ConversationSummary`): `origin: "agent"`, `askedBy` with only the
    /// field that is set, `mandate: "answer"`, and `author: "agent"` turns.
    /// A summary from a server that predates them reads as an `answer`
    /// conversation that no agent asked.
    #[test]
    fn an_agent_conversation_names_its_asker_on_the_wire() {
        let asked_by = ConversationAskedBy {
            session_id: Some("s_1".into()),
            label: None,
        };
        assert_eq!(
            serde_json::to_value(&asked_by).unwrap(),
            serde_json::json!({ "sessionId": "s_1" })
        );
        assert_eq!(
            serde_json::to_value(ConversationOrigin::Agent).unwrap(),
            "agent"
        );
        assert_eq!(serde_json::to_value(TurnAuthor::Agent).unwrap(), "agent");
        assert_eq!(
            serde_json::to_value(ConversationMandate::Answer).unwrap(),
            "answer"
        );
        assert!(TurnAuthor::Agent.is_question() && TurnAuthor::Operator.is_question());
        assert!(!TurnAuthor::Manager.is_question() && !TurnAuthor::System.is_question());

        let older = serde_json::json!({
            "id": "conv_1", "title": "t", "origin": "operator", "originReason": null,
            "splitFrom": null, "state": "active", "createdAt": "2026-11-18T09:00:00Z",
            "lastActivityAt": "2026-11-18T09:00:00Z", "settledAt": null, "settleNote": null,
            "hidesAt": null, "unread": false, "turnCount": 0, "lastTurn": null,
            "waiting": { "proposedAreqs": 0, "feedbackRequests": 0 }, "summary": null,
            "currentSessionId": null
        });
        let summary: ConversationSummary = serde_json::from_value(older).unwrap();
        assert_eq!(summary.asked_by, None);
        assert_eq!(summary.mandate, ConversationMandate::Answer);

        let request: CreateConversationRequest =
            serde_json::from_value(serde_json::json!({ "message": "m", "asker": "fleet-ask" }))
                .unwrap();
        assert_eq!(request.asker.as_deref(), Some("fleet-ask"));
        assert!(
            serde_json::from_value::<CreateConversationRequest>(
                serde_json::json!({ "message": "m", "mandate": "decide" })
            )
            .is_err(),
            "only the built mandates are accepted"
        );
    }
}
