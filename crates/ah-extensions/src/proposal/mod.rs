// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Approval proposals: what the Connector Tool Gateway holds in place of a
//! write-gated tool call (`specs/Department-SaaS-Connectors.md` §"Read-Only
//! Default vs. Write-Gated Tool Policies", milestone M3).
//!
//! A write-gated tool is structurally blocked from direct execution. When an
//! agent invokes one, [`hold_write_gated_call`]:
//!
//! 1. re-evaluates the connector's `[connector_policy]`
//!    ([`crate::capability::evaluate_connector_tool`]) and refuses anything but a
//!    write-gated tool;
//! 2. extracts the monetary amount when the rule names an `amount_field`,
//!    **failing closed** on a missing or malformed one;
//! 3. routes the proposal along `OrgContext::escalation_chain(approval_category)`
//!    and checks each approver's spend envelope against the amount
//!    ([`compute_routing`]);
//! 4. writes the Markdown proposal artifact `<artifact_dir>/prop_<ULID>.md`
//!    into the workspace ([`artifact`]);
//! 5. returns the record, for the caller to record in the server's proposal
//!    store (the REST server's `ah_local_db::ConnectorProposalStore`), and the
//!    `DraftApproval` notices for the approvers ([`DraftApprovalNotice`]);
//!    publishing them is the caller's seam. A caller that cannot record the
//!    proposal abandons it ([`HeldProposal::abandon`]), which removes the
//!    artifact.
//!
//! Nothing here calls the external API. Approval executes the held call once,
//! under the proposal id as its idempotency key; the library side of that is the
//! state machine on [`ProposalRecord`] ([`ProposalRecord::decide`],
//! [`ProposalRecord::begin_execution`], [`ProposalRecord::record_execution`])
//! and the append-only receipt ([`artifact::append_section`]); the effect itself
//! is the REST server's shared operation executor.
//!
//! # Why the proposal store, not the artifact, is authoritative
//!
//! The artifact is written into the **workspace**, which the requesting agent
//! can write. It is the human-readable view (and receives the decision and the
//! receipt), but what is executed is the call recorded in the server's
//! database, which the agent cannot reach: an agent that edits its pending
//! proposal's payload after the approver was notified changes nothing that will
//! run. The database row is the [`ProposalRecord`] serialized as JSON; its
//! state transitions are the methods below, and the store applies each one as
//! a compare-and-swap, so concurrent decisions of one proposal serialize.
//!
//! # Authority
//!
//! The approval authority is the org context's, unchanged
//! ([`authorize_decision`]): a person in the category's escalation chain or
//! holding its grant may decide, and a spend-bearing proposal needs an approver
//! whose own envelope covers the amount. A request over a person's envelope is
//! refused (never silently approved) and escalated to the next chain level
//! whose envelope covers it. The envelope is the per-request ceiling the org
//! context defines (`MonthlyUsd::covers`); there is no cumulative spend ledger
//! here (`specs/Organizational-Context.md` §"Escalation and spend-envelope
//! consumption").

pub mod artifact;
pub mod credential;

use std::path::{Path, PathBuf};

use ah_org_context::{OrgContext, RequestCategory};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::capability::{ConnectorToolDecision, ForbiddenReason, evaluate_connector_tool};
use crate::schema::{ConnectorPolicy, WriteGatedToolRule};

pub use credential::{ApproverCredentialDir, CredentialDirError};

/// The schema tag of a [`ProposalRecord`].
pub const PROPOSAL_SCHEMA: &str = "ah.connector-proposal.v1";

/// The longest tool-call arguments a proposal will hold, as compact JSON. A
/// proposal is an artifact a human reads and a payload the executor sends, so
/// an unbounded one is refused rather than written.
pub const MAX_ARGUMENT_BYTES: usize = 256 * 1024;

/// The longest approver note kept, in characters.
pub const MAX_NOTE_CHARS: usize = 2000;

/// The most supporting documents one proposal cites.
pub const MAX_SUPPORTING_DOCUMENTS: usize = 32;

/// The recipient role a `DraftApproval` notice falls back to when no org
/// escalation chain resolves (a solo workspace): the same fixed approver role
/// the moderated-driving proposal queue uses.
pub const SOLO_APPROVER_ROLE: &str = "session_approver";

/// The role name given to the synthesized level of grant holders, used when a
/// category has no escalation chain but people hold its grant.
pub const GRANT_HOLDERS_LEVEL: &str = "(grant holders)";

/// The largest amount accepted from an `amount_field` (USD). A bound keeps a
/// hostile `1e308` from being compared as though it were a plausible spend.
pub const MAX_AMOUNT_USD: f64 = 1.0e12;

// ---------------------------------------------------------------------------
// Identifiers
// ---------------------------------------------------------------------------

const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// A new proposal id: `prop_` and a 26-character [ULID](https://github.com/ulid/spec)
/// (48-bit millisecond timestamp, 80 random bits, Crockford base32), so ids
/// sort by creation time and cannot be guessed.
pub fn new_proposal_id(now: DateTime<Utc>) -> String {
    let millis = u128::try_from(now.timestamp_millis().max(0)).unwrap_or(0) & ((1u128 << 48) - 1);
    let random = uuid::Uuid::new_v4();
    let mut low = 0u128;
    for byte in &random.as_bytes()[..10] {
        low = (low << 8) | u128::from(*byte);
    }
    let value = (millis << 80) | low;
    let mut ulid = String::with_capacity(5 + 26);
    ulid.push_str("prop_");
    for index in (0..26).rev() {
        // 26 symbols x 5 bits = 130 bits; the leading symbol carries 3.
        let symbol = usize::try_from((value >> (index * 5)) & 0x1f).unwrap_or(0);
        ulid.push(char::from(CROCKFORD[symbol]));
    }
    ulid
}

/// Whether `candidate` is exactly a proposal id: `prop_` and 26 Crockford
/// base32 characters whose first is `0`-`7` (a ULID's 48-bit timestamp keeps
/// the top symbol under 8). Checked before an id is used in a file name.
pub fn is_proposal_id(candidate: &str) -> bool {
    let Some(ulid) = candidate.strip_prefix("prop_") else {
        return false;
    };
    ulid.len() == 26
        && ulid.bytes().next().is_some_and(|first| (b'0'..=b'7').contains(&first))
        && ulid.bytes().all(|byte| CROCKFORD.contains(&byte))
}

// ---------------------------------------------------------------------------
// The record
// ---------------------------------------------------------------------------

/// A proposal's decision state. The spec's `--status` filter values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalStatus {
    /// Waiting for an approver.
    Pending,
    /// An authorized approver approved it (its execution is tracked by
    /// [`ExecutionState`]).
    Approved,
    /// An authorized approver rejected it; it will never run.
    Rejected,
}

impl ProposalStatus {
    /// The wire / artifact token.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
        }
    }

    /// Parse a `--status` value.
    pub fn parse(token: &str) -> Option<Self> {
        match token {
            "pending" => Some(Self::Pending),
            "approved" => Some(Self::Approved),
            "rejected" => Some(Self::Rejected),
            _ => None,
        }
    }
}

/// Who may decide, as the server resolved the caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Approver {
    /// The authenticated principal (an account id, or the single-user default).
    pub subject: String,
    /// The org person the principal maps to, if any.
    pub person: Option<String>,
}

/// The approve / reject choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Approve (and execute).
    Approve,
    /// Reject.
    Reject,
}

/// A decision, as recorded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalDecision {
    /// The authenticated principal.
    pub subject: String,
    /// The org person it mapped to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person: Option<String>,
    /// RFC 3339 time of the decision.
    pub at: String,
    /// The approver's note (required to reject by the CLI).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Which proof of the local owner decided: [`OWNER_CREDENTIAL_APPROVER_TOKEN`],
    /// [`OWNER_CREDENTIAL_GUI_TOKEN`] or [`OWNER_CREDENTIAL_WEBUI_SESSION`].
    /// `None` for a signed-in principal (its `subject` says who) and for
    /// decisions recorded before it existed (`specs/Department-SaaS-Connectors.md`
    /// § Approval Proposals, "The WebUI decides as the local owner").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

/// [`ProposalDecision::credential`] of a decision made with the local approver
/// credential (`X-AH-Proposal-Approver`).
pub const OWNER_CREDENTIAL_APPROVER_TOKEN: &str = "approver_token";
/// [`ProposalDecision::credential`] of a decision made with the Electron GUI's
/// token (`Authorization: AhUiToken`).
pub const OWNER_CREDENTIAL_GUI_TOKEN: &str = "gui_token";
/// [`ProposalDecision::credential`] of a decision made with the signed-in
/// WebUI's `ah_ui_session` cookie from the WebUI's own page
/// (`Sec-Fetch-Site: same-origin` and `X-AH-Requested-With: webui`).
pub const OWNER_CREDENTIAL_WEBUI_SESSION: &str = "webui_session";

/// One time a request over an approver's spend envelope was escalated.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EscalationRecord {
    /// Who tried to approve.
    pub from_subject: String,
    /// Their person id, when bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_person: Option<String>,
    /// The chain role the request was escalated to, or `None` when no level
    /// covers it (the chain is exhausted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_role: Option<String>,
    /// RFC 3339 time.
    pub at: String,
}

/// What executing an approved proposal's effect proved.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExecutionReceipt {
    /// `effect_performed` (the receiver answered 2xx), `execution_failed` (it
    /// answered otherwise: never retried) or `dispatch_failed` (the request was
    /// never sent).
    pub outcome: String,
    /// The idempotency key the effect carried: the proposal id, the same on
    /// every attempt.
    pub idempotency_key: String,
    /// The receiver's HTTP status, when it answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// The receiver's answer (JSON, or its text), or why there is none.
    pub response: Value,
    /// RFC 3339 time the outcome was recorded.
    pub at: String,
    /// How many sends it took.
    pub attempts: u32,
}

/// Where an approved proposal's effect stands.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ExecutionState {
    /// Not approved yet (or rejected): nothing was sent.
    NotStarted,
    /// An executor claimed the effect and has not recorded its outcome.
    Executing {
        /// RFC 3339 time of the claim.
        claimed_at: String,
        /// Claims so far (a recovery claims again under the same key).
        attempts: u32,
        /// The claim's own random token. Only the executor holding it may
        /// record the outcome ([`ProposalRecord::record_execution`]), so an
        /// executor whose lease lapsed and was taken over cannot overwrite
        /// what the newer claim records.
        #[serde(default)]
        claim: String,
        /// How long the claim is held before another approval may take it
        /// over, in seconds: at least the executor's worst-case send time.
        #[serde(default = "default_claim_lease_seconds")]
        lease_seconds: i64,
    },
    /// The receiver answered 2xx: the effect happened exactly once.
    Executed {
        /// The receipt.
        receipt: ExecutionReceipt,
    },
    /// The effect did not happen: the receiver refused it, or the request was
    /// never sent.
    Failed {
        /// The receipt.
        receipt: ExecutionReceipt,
        /// Whether sending again is safe: true only when nothing was sent.
        retryable: bool,
    },
    /// The request may have reached the receiver but no answer came back, and
    /// the registration gives no way to tell: sending again could do the
    /// effect twice.
    Ambiguous {
        /// RFC 3339 time it became ambiguous.
        since: String,
        /// Why.
        reason: String,
        /// Sends so far.
        attempts: u32,
    },
}

impl ExecutionState {
    /// The state's token: `not_started`, `executing`, `executed`, `failed` or
    /// `ambiguous` (the wire's `execution.state` and the proposal store's
    /// `execution_state` column).
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NotStarted => "not_started",
            Self::Executing { .. } => "executing",
            Self::Executed { .. } => "executed",
            Self::Failed { .. } => "failed",
            Self::Ambiguous { .. } => "ambiguous",
        }
    }
}

/// One level of a proposal's approval route, as computed when it was held.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutedLevel {
    /// The chain role asked at this level.
    pub role: String,
    /// The people who hold it.
    pub people: Vec<String>,
    /// The subset whose spend envelope covers the amount (everyone, when the
    /// proposal carries no amount).
    pub covering: Vec<String>,
    /// Whether the role's own `[spend]` envelope covers the amount (always,
    /// when the proposal carries none). It decides the routing of a level
    /// nobody holds yet: a template's owner role carries its envelope before a
    /// person is bound to it.
    #[serde(default)]
    pub role_covers: bool,
}

impl RoutedLevel {
    /// Whether approvers can be told at this level: a person covers the amount,
    /// or nobody holds the role (so it is asked by role) and its envelope
    /// covers it.
    pub fn notifiable(&self) -> bool {
        !self.covering.is_empty() || (self.people.is_empty() && self.role_covers)
    }
}

/// How the route resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingOutcome {
    /// A solo workspace (no `[org]` sections): the local user approves.
    Unrestricted,
    /// Routed to `notify_level`.
    Routed,
    /// People hold the chain's roles, but none has an envelope that covers the
    /// amount. Nobody can approve until the org changes; rejecting still works.
    EnvelopeExhausted,
    /// The category has no chain and nobody holds its grant.
    NoApprover,
}

/// Where a proposal was routed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApprovalRouting {
    /// The request category (`spend.approve`, `publication.approve`,
    /// `legal.approve`).
    pub category: String,
    /// The amount checked against the envelopes, when the rule has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount_usd: Option<f64>,
    /// The escalation chain's roles, in order.
    pub chain: Vec<String>,
    /// Each chain level with its people.
    pub levels: Vec<RoutedLevel>,
    /// The level approvers were notified at: the first with a person whose
    /// envelope covers the amount.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_level: Option<usize>,
    /// How it resolved.
    pub outcome: RoutingOutcome,
}

/// A held write-gated tool call: what the proposal store records (as JSON) and
/// the artifact shows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProposalRecord {
    /// [`PROPOSAL_SCHEMA`].
    pub schema: String,
    /// `prop_<ULID>`; also the effect's idempotency key.
    pub id: String,
    /// The connector Extension the tool belongs to.
    pub extension: String,
    /// The connector's department.
    pub department: String,
    /// The write-gated tool.
    pub tool: String,
    /// The approval category of the rule.
    pub approval_category: String,
    /// The exact tool-call arguments that run on approval.
    pub arguments: Value,
    /// The rule's `amount_field`, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount_field: Option<String>,
    /// The amount extracted from `arguments` at `amount_field`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount_usd: Option<f64>,
    /// The requesting session, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The canonical workspace root the artifact is written under.
    pub workspace_root: PathBuf,
    /// The artifact's workspace-relative path, with `/` separators.
    pub artifact_path: String,
    /// A deterministic one-line description.
    pub summary: String,
    /// Workspace-relative paths of the documents the call cites.
    #[serde(default)]
    pub supporting_documents: Vec<String>,
    /// RFC 3339 creation time.
    pub created_at: String,
    /// The approval route.
    pub routing: ApprovalRouting,
    /// The decision state.
    pub status: ProposalStatus,
    /// The decision, once made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<ProposalDecision>,
    /// Escalations of over-envelope approval attempts.
    #[serde(default)]
    pub escalations: Vec<EscalationRecord>,
    /// The effect's state.
    pub execution: ExecutionState,
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Why an amount could not be taken from the arguments.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AmountError {
    /// The path leads nowhere in the arguments.
    #[error("the arguments carry no value at {0}")]
    Missing(String),
    /// The value is not a JSON number (a numeric string is refused).
    #[error("the value at {0} is not a JSON number")]
    NotANumber(String),
    /// The number is negative, not finite or implausibly large.
    #[error("the amount at {0} must be between 0 and {MAX_AMOUNT_USD} USD")]
    OutOfRange(String),
}

/// Why a write-gated call could not be held.
#[derive(Debug, thiserror::Error)]
pub enum ProposalError {
    /// The tool is not write-gated under the connector's policy, so this is
    /// not a call the gateway may hold (it is read-only, forbidden or
    /// unclassified).
    #[error("tool '{tool}' is not a write-gated tool of this connector ({reason})")]
    NotWriteGated {
        /// The tool.
        tool: String,
        /// What the policy says it is.
        reason: String,
    },
    /// The arguments are not acceptable (not a JSON object, or too large).
    #[error("invalid tool arguments: {0}")]
    InvalidArguments(String),
    /// The rule names an `amount_field` and the arguments do not yield a valid
    /// amount. The call is refused: a spend that cannot be measured cannot be
    /// checked against an envelope.
    #[error("{0}")]
    Amount(#[from] AmountError),
    /// The artifact directory or a cited document path is unsafe.
    #[error("unsafe path: {0}")]
    UnsafePath(String),
    /// The artifact could not be written.
    #[error("could not write the proposal artifact: {0}")]
    Artifact(String),
}

/// Why a decision was refused.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum DecisionError {
    /// The proposal was already decided.
    #[error("proposal {id} is already {status}")]
    AlreadyDecided {
        /// The proposal.
        id: String,
        /// Its status token.
        status: &'static str,
    },
    /// The caller is not in the approval chain and does not hold the grant.
    #[error("{0}")]
    NotAuthorized(String),
    /// The amount exceeds the caller's spend envelope.
    #[error(
        "the amount ({amount_usd} USD) exceeds the approver's spend envelope; {}",
        match escalate_to {
            Some(role) => format!("it is escalated to the '{role}' level of the {category} chain"),
            None => format!("no level of the {category} chain has an envelope that covers it"),
        }
    )]
    SpendEnvelopeExceeded {
        /// The amount.
        amount_usd: f64,
        /// The category whose chain applies.
        category: String,
        /// The next chain role whose envelope covers it, if any.
        escalate_to: Option<String>,
    },
}

/// Why an execution could not be claimed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ExecutionClaimError {
    /// The proposal is not approved.
    #[error("proposal {id} is {status}, not approved")]
    NotApproved {
        /// The proposal.
        id: String,
        /// Its status token.
        status: &'static str,
    },
    /// The effect already happened: a replay is refused.
    #[error("proposal {0} was already executed; the effect is not repeated")]
    AlreadyExecuted(String),
    /// The effect failed without a safe retry.
    #[error("proposal {0}'s effect failed and is not retried")]
    FailedPermanently(String),
    /// Another executor holds a live claim.
    #[error("proposal {0} is being executed")]
    InProgress(String),
    /// The claim this executor held lapsed and another approval took the
    /// effect over: its outcome is not recorded.
    #[error(
        "proposal {0}'s execution claim was taken over by a later approval; this attempt's \
         outcome is not recorded"
    )]
    StaleClaim(String),
}

// ---------------------------------------------------------------------------
// Amount extraction
// ---------------------------------------------------------------------------

/// Read the monetary amount of a call: the JSON number at `path` (the
/// restricted form `$.<key>[.<key>…]` the manifest validates) in `arguments`.
///
/// Strict on purpose. A numeric string, a boolean, `null`, a negative or
/// non-finite number and an absent field are each refused
/// ([`AmountError`]) because the amount is the input of an authorization
/// decision: guessing at it (treating "150" as 150, or a missing one as 0)
/// would let a malformed call skip the spend check.
pub fn extract_amount(arguments: &Value, path: &str) -> Result<f64, AmountError> {
    let Some(keys) = path.strip_prefix("$.") else {
        return Err(AmountError::Missing(path.to_string()));
    };
    let mut cursor = arguments;
    for key in keys.split('.') {
        cursor = cursor
            .as_object()
            .and_then(|object| object.get(key))
            .ok_or_else(|| AmountError::Missing(path.to_string()))?;
    }
    let number = cursor.as_f64().filter(|_| cursor.is_number());
    let Some(amount) = number else {
        return Err(AmountError::NotANumber(path.to_string()));
    };
    if !amount.is_finite() || !(0.0..=MAX_AMOUNT_USD).contains(&amount) {
        return Err(AmountError::OutOfRange(path.to_string()));
    }
    Ok(amount)
}

// ---------------------------------------------------------------------------
// Routing and authority
// ---------------------------------------------------------------------------

/// Whether the role's own `[spend]` envelope covers `amount_usd` (always, with
/// no amount).
fn role_covers(org: &OrgContext, role: &str, amount_usd: Option<f64>) -> bool {
    match amount_usd {
        None => true,
        Some(amount) => org
            .spend
            .as_ref()
            .and_then(|spend| spend.0.get(role))
            .is_some_and(|envelope| envelope.monthly_usd.covers(Some(amount))),
    }
}

fn covers(org: &OrgContext, person: &str, amount_usd: Option<f64>) -> bool {
    match amount_usd {
        None => true,
        Some(amount) => {
            org.spend_envelope(person).is_some_and(|envelope| envelope.covers(Some(amount)))
        }
    }
}

/// Route a proposal of `category` along the org's escalation chain.
///
/// Each chain level is a role and its people. With an `amount_usd`, a person
/// *covers* it when their spend envelope does ([`ah_org_context::MonthlyUsd::covers`]);
/// the proposal is routed to the first level with a person who covers it, so an
/// amount over the first role's envelope escalates to the next level instead of
/// waiting on someone who could not approve it. A category with no chain
/// routes to the people who hold its grant. A solo workspace (no org context)
/// is [`RoutingOutcome::Unrestricted`].
pub fn compute_routing(
    org: &OrgContext,
    category: RequestCategory,
    amount_usd: Option<f64>,
) -> ApprovalRouting {
    let mut routing = ApprovalRouting {
        category: category.as_str().to_string(),
        amount_usd,
        chain: Vec::new(),
        levels: Vec::new(),
        notify_level: None,
        outcome: RoutingOutcome::Unrestricted,
    };
    if org.is_unrestricted() {
        return routing;
    }
    let chain_levels = org.escalation_levels(category);
    routing.chain = chain_levels.iter().map(|level| level.role.to_string()).collect();
    let mut levels: Vec<RoutedLevel> = chain_levels
        .iter()
        .map(|level| RoutedLevel {
            role: level.role.to_string(),
            people: level.people.iter().map(|person| (*person).to_string()).collect(),
            covering: level
                .people
                .iter()
                .filter(|person| covers(org, person, amount_usd))
                .map(|person| (*person).to_string())
                .collect(),
            role_covers: role_covers(org, level.role, amount_usd),
        })
        .collect();
    if levels.is_empty() {
        // No chain for the category: the grant is the authority.
        let holders: Vec<String> = org
            .people
            .iter()
            .filter(|person| org.resolve(&person.id, None).holds(category))
            .map(|person| person.id.clone())
            .collect();
        if !holders.is_empty() {
            levels.push(RoutedLevel {
                role: GRANT_HOLDERS_LEVEL.to_string(),
                covering: holders
                    .iter()
                    .filter(|person| covers(org, person, amount_usd))
                    .cloned()
                    .collect(),
                people: holders,
                role_covers: false,
            });
        }
    }
    routing.notify_level = levels.iter().position(RoutedLevel::notifiable);
    routing.outcome = if routing.notify_level.is_some() {
        RoutingOutcome::Routed
    } else if !levels.is_empty() {
        RoutingOutcome::EnvelopeExhausted
    } else {
        RoutingOutcome::NoApprover
    };
    routing.levels = levels;
    routing
}

/// Whether `approver` may take `verdict` on `record`, under the org context as
/// it is now (not as it was when the proposal was held, so a role change takes
/// effect on proposals already waiting).
///
/// - A solo workspace (no `[org]` sections) is unrestricted: the one local
///   user decides.
/// - Otherwise the caller must map to an org person who is in the category's
///   escalation chain **or** holds its grant. An unbound identity decides
///   nothing.
/// - Approving a proposal that carries an amount additionally needs the
///   person's own spend envelope to cover it. When it does not, the refusal
///   names the next chain level that could approve it
///   ([`DecisionError::SpendEnvelopeExceeded`]). Rejecting needs no envelope:
///   declining a spend is never a spend.
pub fn authorize_decision(
    org: &OrgContext,
    approver: &Approver,
    record: &ProposalRecord,
    verdict: Verdict,
) -> Result<(), DecisionError> {
    let category = RequestCategory::parse(&record.approval_category).ok_or_else(|| {
        DecisionError::NotAuthorized(format!(
            "proposal {} has an unknown approval category '{}'",
            record.id, record.approval_category
        ))
    })?;
    if org.is_unrestricted() {
        return Ok(());
    }
    let Some(person) = approver.person.as_deref() else {
        return Err(DecisionError::NotAuthorized(format!(
            "'{}' is not bound to a person in the organization's context, so it cannot decide a \
             {} proposal",
            approver.subject,
            category.as_str()
        )));
    };
    let levels = org.escalation_levels(category);
    let own_level = levels.iter().position(|level| level.people.contains(&person));
    let holds_grant = org.resolve(person, None).holds(category);
    if own_level.is_none() && !holds_grant {
        return Err(DecisionError::NotAuthorized(format!(
            "'{person}' is not in the {} escalation chain and does not hold the grant",
            category.as_str()
        )));
    }
    if verdict == Verdict::Approve {
        if let Some(amount) = record.amount_usd {
            if !covers(org, person, Some(amount)) {
                let routing = compute_routing(org, category, Some(amount));
                let from = own_level.map_or(0, |level| level + 1);
                let escalate_to = routing
                    .levels
                    .iter()
                    .enumerate()
                    .skip(from)
                    .find(|(_, level)| level.notifiable())
                    .map(|(_, level)| level.role.clone());
                return Err(DecisionError::SpendEnvelopeExceeded {
                    amount_usd: amount,
                    category: category.as_str().to_string(),
                    escalate_to,
                });
            }
        }
    }
    Ok(())
}

/// The `DraftApproval` notices that escalate `record` after `from` was refused
/// for an over-envelope approval: one set for the next level whose envelope
/// covers the amount (none when the chain is exhausted). Also the record's
/// [`EscalationRecord`].
pub fn escalation_for(
    org: &OrgContext,
    record: &ProposalRecord,
    from: &Approver,
    error: &DecisionError,
    now: DateTime<Utc>,
) -> Option<(EscalationRecord, Vec<DraftApprovalNotice>)> {
    let DecisionError::SpendEnvelopeExceeded { escalate_to, .. } = error else {
        return None;
    };
    let category = RequestCategory::parse(&record.approval_category)?;
    let routing = compute_routing(org, category, record.amount_usd);
    let escalation = EscalationRecord {
        from_subject: from.subject.clone(),
        from_person: from.person.clone(),
        to_role: escalate_to.clone(),
        at: rfc3339(now),
    };
    let notices = escalate_to
        .as_deref()
        .and_then(|role| routing.levels.iter().position(|level| level.role == role))
        .map(|index| notices_for_level(org, record, &routing, index, true))
        .unwrap_or_default();
    Some((escalation, notices))
}

// ---------------------------------------------------------------------------
// Notices
// ---------------------------------------------------------------------------

/// Who a [`DraftApprovalNotice`] is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoticeRecipient {
    /// An Agent Harbor account (a person's `ah_user_ids` entry).
    User(String),
    /// Anyone holding a role (first to respond), for a person with no bound
    /// account and for a solo workspace's fixed approver role.
    Role(String),
}

/// A `DraftApproval` notification to publish for an approver. A neutral value:
/// the REST server turns it into a `NewNotification` for its router.
#[derive(Clone, Debug, PartialEq)]
pub struct DraftApprovalNotice {
    /// Who it is for.
    pub recipient: NoticeRecipient,
    /// The notification title.
    pub title: String,
    /// The notification body: the deterministic summary.
    pub body: String,
    /// Structured data: the proposal id, tool, category, amount, department,
    /// artifact path and the escalation chain.
    pub extras: Value,
    /// The proposal id, so every notice of one proposal correlates.
    pub correlation_id: String,
    /// Stable per proposal, level and recipient, so a retry does not notify twice.
    pub idempotency_key: String,
}

/// The notices for routing level `index`: one per covering person with an
/// account (`ah_user_ids`), and one for the level's role when a covering person
/// has none. A solo workspace gets one notice to [`SOLO_APPROVER_ROLE`].
pub fn notices_for_level(
    org: &OrgContext,
    record: &ProposalRecord,
    routing: &ApprovalRouting,
    index: usize,
    escalation: bool,
) -> Vec<DraftApprovalNotice> {
    let level = routing.levels.get(index);
    let mut recipients: Vec<NoticeRecipient> = Vec::new();
    match level {
        Some(level) => {
            if level.covering.is_empty() && level.people.is_empty() && level.role_covers {
                // Nobody holds the role yet: ask it by role, so whoever is
                // bound to it first can answer.
                recipients.push(NoticeRecipient::Role(level.role.clone()));
            }
            for person in &level.covering {
                let accounts: Vec<&String> = org
                    .people
                    .iter()
                    .find(|candidate| &candidate.id == person)
                    .and_then(|candidate| candidate.ah_user_ids.as_ref())
                    .map(|ids| ids.iter().collect())
                    .unwrap_or_default();
                if accounts.is_empty() {
                    let by_role = NoticeRecipient::Role(level.role.clone());
                    if !recipients.contains(&by_role) {
                        recipients.push(by_role);
                    }
                }
                for account in accounts {
                    let user = NoticeRecipient::User(account.clone());
                    if !recipients.contains(&user) {
                        recipients.push(user);
                    }
                }
            }
        }
        None => recipients.push(NoticeRecipient::Role(SOLO_APPROVER_ROLE.to_string())),
    }
    let verb = if escalation {
        "Escalated approval requested"
    } else {
        "Approval requested"
    };
    let title = match record.amount_usd {
        Some(amount) => format!(
            "{verb}: {} ({}) {amount:.2} USD",
            record.tool, record.approval_category
        ),
        None => format!("{verb}: {} ({})", record.tool, record.approval_category),
    };
    recipients
        .into_iter()
        .map(|recipient| {
            let key_part = match &recipient {
                NoticeRecipient::User(id) => format!("user:{id}"),
                NoticeRecipient::Role(role) => format!("role:{role}"),
            };
            DraftApprovalNotice {
                recipient,
                title: title.clone(),
                body: record.summary.clone(),
                extras: json!({
                    "proposal_id": record.id,
                    "tool": record.tool,
                    "extension": record.extension,
                    "department": record.department,
                    "approval_category": record.approval_category,
                    "amount_usd": record.amount_usd,
                    "artifact_path": record.artifact_path,
                    "session_id": record.session_id,
                    "escalation_chain": routing.chain,
                    "level": level.map(|level| level.role.clone()),
                    "escalated": escalation,
                }),
                correlation_id: record.id.clone(),
                idempotency_key: format!(
                    "{}:{}:{}",
                    record.id,
                    if escalation { "escalation" } else { "routed" },
                    key_part
                ),
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// The state machine
// ---------------------------------------------------------------------------

/// RFC 3339 with seconds, UTC.
pub fn rfc3339(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// The shortest claim lease: a claim younger than its lease with no recorded
/// outcome belongs to a live executor and is not taken over. The REST server
/// asks for more when its worst-case send time is longer
/// ([`ProposalRecord::decide`] and [`ProposalRecord::begin_execution`] take the
/// lease, and never go below this).
pub const EXECUTION_CLAIM_LEASE_SECONDS: i64 = 120;

fn default_claim_lease_seconds() -> i64 {
    EXECUTION_CLAIM_LEASE_SECONDS
}

/// A fresh claim token: 122 random bits from the OS random source.
fn new_claim_token() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

impl ProposalRecord {
    /// Decide a pending proposal. The caller has already passed
    /// [`authorize_decision`]. Approving also claims the execution
    /// ([`ExecutionState::Executing`], with a fresh claim token and a lease of
    /// `lease_seconds`, at least [`EXECUTION_CLAIM_LEASE_SECONDS`]) in the same
    /// transition, so of two concurrent approvals exactly one succeeds and the
    /// other finds the proposal decided. The token is
    /// [`Self::execution_claim`].
    pub fn decide(
        &mut self,
        approver: &Approver,
        verdict: Verdict,
        note: Option<&str>,
        now: DateTime<Utc>,
        lease_seconds: i64,
    ) -> Result<(), DecisionError> {
        if self.status != ProposalStatus::Pending {
            return Err(DecisionError::AlreadyDecided {
                id: self.id.clone(),
                status: self.status.as_str(),
            });
        }
        self.decision = Some(ProposalDecision {
            subject: approver.subject.clone(),
            person: approver.person.clone(),
            at: rfc3339(now),
            note: note.map(clean_note).filter(|note| !note.is_empty()),
            credential: None,
        });
        match verdict {
            Verdict::Approve => {
                self.status = ProposalStatus::Approved;
                self.execution = ExecutionState::Executing {
                    claimed_at: rfc3339(now),
                    attempts: 1,
                    claim: new_claim_token(),
                    lease_seconds: lease_seconds.max(EXECUTION_CLAIM_LEASE_SECONDS),
                };
            }
            Verdict::Reject => {
                self.status = ProposalStatus::Rejected;
                self.execution = ExecutionState::NotStarted;
            }
        }
        Ok(())
    }

    /// Claim the effect of an approved proposal again, to finish what an
    /// earlier attempt left open. Allowed when the earlier attempt never sent
    /// ([`ExecutionState::Failed`] with `retryable`), lost its answer
    /// ([`ExecutionState::Ambiguous`]) or stopped holding its claim (older
    /// than the lease that claim recorded); the caller then sends under the
    /// same idempotency key, as the registration permits. A proposal whose
    /// effect happened is refused, which is the duplicate-replay guarantee.
    ///
    /// The new claim gets a fresh token, so the executor whose claim lapsed
    /// can no longer record an outcome ([`Self::record_execution`]).
    pub fn begin_execution(
        &mut self,
        now: DateTime<Utc>,
        lease_seconds: i64,
    ) -> Result<(), ExecutionClaimError> {
        if self.status != ProposalStatus::Approved {
            return Err(ExecutionClaimError::NotApproved {
                id: self.id.clone(),
                status: self.status.as_str(),
            });
        }
        let attempts = match &self.execution {
            ExecutionState::Executed { .. } => {
                return Err(ExecutionClaimError::AlreadyExecuted(self.id.clone()));
            }
            ExecutionState::Failed {
                retryable: false, ..
            } => {
                return Err(ExecutionClaimError::FailedPermanently(self.id.clone()));
            }
            ExecutionState::Failed {
                receipt,
                retryable: true,
            } => receipt.attempts,
            ExecutionState::Ambiguous { attempts, .. } => *attempts,
            ExecutionState::Executing {
                claimed_at,
                attempts,
                lease_seconds: held_for,
                ..
            } => {
                let claimed = DateTime::parse_from_rfc3339(claimed_at)
                    .map(|time| time.with_timezone(&Utc))
                    .ok();
                let lease = (*held_for).max(EXECUTION_CLAIM_LEASE_SECONDS);
                let lapsed = claimed.is_none_or(|claimed| (now - claimed).num_seconds() >= lease);
                if !lapsed {
                    return Err(ExecutionClaimError::InProgress(self.id.clone()));
                }
                *attempts
            }
            ExecutionState::NotStarted => 0,
        };
        self.execution = ExecutionState::Executing {
            claimed_at: rfc3339(now),
            attempts: attempts.saturating_add(1),
            claim: new_claim_token(),
            lease_seconds: lease_seconds.max(EXECUTION_CLAIM_LEASE_SECONDS),
        };
        Ok(())
    }

    /// The token of the live execution claim, if the effect is claimed.
    pub fn execution_claim(&self) -> Option<&str> {
        match &self.execution {
            ExecutionState::Executing { claim, .. } => Some(claim),
            _ => None,
        }
    }

    /// Record how an execution ended, for the executor holding `claim`.
    ///
    /// Refused ([`ExecutionClaimError::StaleClaim`], nothing changes) unless
    /// the effect is still claimed under that token: an executor that
    /// outlasted its lease, whose claim another approval took over, must not
    /// overwrite what the newer claim records (an `executed` included).
    pub fn record_execution(
        &mut self,
        claim: &str,
        state: ExecutionState,
    ) -> Result<(), ExecutionClaimError> {
        match &self.execution {
            ExecutionState::Executing { claim: held, .. } if !held.is_empty() && held == claim => {
                self.execution = state;
                Ok(())
            }
            _ => Err(ExecutionClaimError::StaleClaim(self.id.clone())),
        }
    }

    /// Reject an approved proposal whose call the executor holding `claim` has
    /// not sent, because the capability policy now denies it
    /// (`specs/Interactive-Login-Requests.md` APR-AREQ10, "Held steps": "A
    /// tightening applies to every step not yet run [...] before the step is
    /// handed to whatever runs it [...] if it is `denied`, it is rejected with
    /// the note 'denied by policy, revision N'"). The decision becomes
    /// `rejector`'s with `note`, and the effect [`ExecutionState::NotStarted`]:
    /// nothing was sent.
    ///
    /// Only the executor holding the live claim may do this, and only for a
    /// claim it took on a call no earlier claim may have sent: the caller
    /// keeps an effect that may have reached the receiver
    /// [`ExecutionState::Ambiguous`] instead. Refused
    /// ([`ExecutionClaimError::NotApproved`] or
    /// [`ExecutionClaimError::StaleClaim`], nothing changes) otherwise.
    pub fn reject_unsent(
        &mut self,
        claim: &str,
        rejector: &Approver,
        note: &str,
        now: DateTime<Utc>,
    ) -> Result<(), ExecutionClaimError> {
        if self.status != ProposalStatus::Approved {
            return Err(ExecutionClaimError::NotApproved {
                id: self.id.clone(),
                status: self.status.as_str(),
            });
        }
        if self.execution_claim().is_none_or(|held| held.is_empty() || held != claim) {
            return Err(ExecutionClaimError::StaleClaim(self.id.clone()));
        }
        self.decision = Some(ProposalDecision {
            subject: rejector.subject.clone(),
            person: rejector.person.clone(),
            at: rfc3339(now),
            note: Some(clean_note(note)).filter(|note| !note.is_empty()),
            credential: None,
        });
        self.status = ProposalStatus::Rejected;
        self.execution = ExecutionState::NotStarted;
        Ok(())
    }

    /// Whether the effect has a receipt to append to the artifact: it ended,
    /// either way (an ambiguous or running effect has none yet).
    pub fn receipt(&self) -> Option<&ExecutionReceipt> {
        match &self.execution {
            ExecutionState::Executed { receipt } | ExecutionState::Failed { receipt, .. } => {
                Some(receipt)
            }
            _ => None,
        }
    }
}

/// An approver note as stored: control characters (a newline stays a space)
/// dropped, trimmed, and bounded to [`MAX_NOTE_CHARS`].
fn clean_note(note: &str) -> String {
    note.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .chars()
        .take(MAX_NOTE_CHARS)
        .collect()
}

// ---------------------------------------------------------------------------
// Holding a write-gated call
// ---------------------------------------------------------------------------

/// A write-gated call to hold.
#[derive(Clone, Debug)]
pub struct HoldRequest<'a> {
    /// The connector Extension the tool belongs to.
    pub extension: &'a str,
    /// Its validated `[connector_policy]`.
    pub policy: &'a ConnectorPolicy,
    /// The invoked tool.
    pub tool: &'a str,
    /// The tool arguments (a JSON object; `null` means none).
    pub arguments: Value,
    /// The requesting session, when known.
    pub session_id: Option<&'a str>,
    /// Workspace-relative paths of the documents the call cites.
    pub supporting_documents: Vec<String>,
    /// The workspace the artifact is written under.
    pub workspace_root: &'a Path,
}

/// The inputs a hold reads besides the request.
pub struct HoldContext<'a> {
    /// The workspace's org context (a solo workspace resolves to the
    /// unrestricted one).
    pub org: &'a OrgContext,
    /// The time to stamp.
    pub now: DateTime<Utc>,
}

/// A held proposal: its artifact is written, and the caller records it.
#[derive(Clone, Debug)]
pub struct HeldProposal {
    /// The proposal, for the caller to record.
    pub record: ProposalRecord,
    /// The `DraftApproval` notices to publish, one per approver recipient.
    pub notices: Vec<DraftApprovalNotice>,
}

impl HeldProposal {
    /// Give the proposal up because it could not be recorded: remove the
    /// artifact [`hold_write_gated_call`] wrote (best-effort), so nothing is
    /// left half-written. The agent's call is then refused.
    pub fn abandon(&self) {
        artifact::remove(&self.record);
    }

    /// The structured answer the agent receives in place of a tool result, so
    /// its session can finish cleanly without hanging:
    /// `{ "status": "proposal_queued", "proposal_id": …, "artifact_path": … }`.
    pub fn agent_answer(&self) -> Value {
        json!({
            "status": "proposal_queued",
            "proposal_id": self.record.id,
            "artifact_path": self.record.artifact_path,
            "approval_category": self.record.approval_category,
        })
    }
}

/// The deterministic one-line description of a call.
fn describe_call(
    extension: &str,
    department: &str,
    tool: &str,
    arguments: &Value,
    amount_usd: Option<f64>,
) -> String {
    let fields = arguments.as_object().map_or(0, serde_json::Map::len);
    let mut summary = format!(
        "Call write-gated tool `{tool}` of connector `{extension}` (department `{department}`) \
         with {fields} argument field{}",
        if fields == 1 { "" } else { "s" }
    );
    if let Some(amount) = amount_usd {
        summary.push_str(&format!("; amount {amount:.2} USD"));
    }
    summary.push('.');
    summary
}

/// Whether `doc` is an acceptable workspace-relative path to cite: relative,
/// portable components, no `..`.
pub(crate) fn is_safe_relative_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 512
        && !path.starts_with('/')
        && !path.contains('\\')
        && path.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && !part.chars().any(|c| {
                    c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|' | '`')
                })
        })
}

/// Hold a write-gated tool call: write the proposal artifact and return the
/// proposal with the notices to publish. The external API is never called.
///
/// The caller records the returned [`HeldProposal::record`] in the proposal
/// store before it publishes a notice or answers the agent, and abandons it
/// ([`HeldProposal::abandon`]) when it cannot, so a proposal that was not
/// recorded leaves no artifact behind.
///
/// Fails closed: a tool the policy does not classify as write-gated, an
/// `amount_field` that yields no valid amount, an unsafe `artifact_dir` or an
/// unwritable artifact each refuse the call, and nothing is written.
pub fn hold_write_gated_call(
    request: HoldRequest<'_>,
    context: &HoldContext<'_>,
) -> Result<HeldProposal, ProposalError> {
    let rule: &WriteGatedToolRule = match evaluate_connector_tool(request.policy, request.tool) {
        ConnectorToolDecision::WriteGated(rule) => rule,
        ConnectorToolDecision::ReadOnly(_) => {
            return Err(ProposalError::NotWriteGated {
                tool: request.tool.to_string(),
                reason: "it is read-only".to_string(),
            });
        }
        ConnectorToolDecision::Forbidden(reason) => {
            return Err(ProposalError::NotWriteGated {
                tool: request.tool.to_string(),
                reason: forbidden_reason(reason),
            });
        }
    };
    // The rule's bundle is the category it routes to: for every built-in
    // rule, the one it named before capabilities replaced
    // `approval_category`.
    let approval_category = rule.approval_category().ok_or_else(|| {
        ProposalError::InvalidArguments(format!(
            "rule for '{}' names the unregistered capability '{}'",
            rule.tool, rule.capability
        ))
    })?;
    let category = RequestCategory::parse(approval_category).ok_or_else(|| {
        ProposalError::InvalidArguments(format!(
            "rule for '{}' has the unknown approval category '{approval_category}'",
            rule.tool
        ))
    })?;

    let arguments = match request.arguments {
        Value::Null => Value::Object(serde_json::Map::new()),
        object @ Value::Object(_) => object,
        _ => {
            return Err(ProposalError::InvalidArguments(
                "the arguments must be a JSON object".to_string(),
            ));
        }
    };
    let encoded = serde_json::to_vec(&arguments)
        .map_err(|err| ProposalError::InvalidArguments(err.to_string()))?;
    if encoded.len() > MAX_ARGUMENT_BYTES {
        return Err(ProposalError::InvalidArguments(format!(
            "the arguments are {} bytes; a proposal holds at most {MAX_ARGUMENT_BYTES}",
            encoded.len()
        )));
    }

    let amount_usd = match rule.amount_field.as_deref() {
        Some(path) => Some(extract_amount(&arguments, path)?),
        None => None,
    };

    if request.supporting_documents.len() > MAX_SUPPORTING_DOCUMENTS {
        return Err(ProposalError::InvalidArguments(format!(
            "a proposal cites at most {MAX_SUPPORTING_DOCUMENTS} supporting documents"
        )));
    }
    for document in &request.supporting_documents {
        if !is_safe_relative_path(document) {
            return Err(ProposalError::UnsafePath(format!(
                "supporting document '{document}' is not a workspace-relative path"
            )));
        }
    }

    let routing = compute_routing(context.org, category, amount_usd);
    let id = new_proposal_id(context.now);
    let summary = describe_call(
        request.extension,
        &request.policy.department,
        &rule.tool,
        &arguments,
        amount_usd,
    );

    let (workspace_root, artifact_path) =
        artifact::reserve_path(request.workspace_root, &rule.artifact_dir, &id)?;
    let record = ProposalRecord {
        schema: PROPOSAL_SCHEMA.to_string(),
        id,
        extension: request.extension.to_string(),
        department: request.policy.department.clone(),
        tool: rule.tool.clone(),
        approval_category: approval_category.to_string(),
        arguments,
        amount_field: rule.amount_field.clone(),
        amount_usd,
        session_id: request.session_id.map(str::to_string),
        workspace_root,
        artifact_path,
        summary,
        supporting_documents: request.supporting_documents,
        created_at: rfc3339(context.now),
        routing,
        status: ProposalStatus::Pending,
        decision: None,
        escalations: Vec::new(),
        execution: ExecutionState::NotStarted,
    };
    // The artifact first: it is the human-visible half and the more likely to
    // fail (permissions, a full disk). The caller then records the proposal,
    // and a recording failure removes the artifact (`HeldProposal::abandon`).
    artifact::write_new(&record)?;

    let notices = match record.routing.notify_level {
        Some(index) => notices_for_level(context.org, &record, &record.routing, index, false),
        None if record.routing.outcome == RoutingOutcome::Unrestricted => {
            notices_for_level(context.org, &record, &record.routing, usize::MAX, false)
        }
        // Nobody can approve it (an exhausted chain, no approver): the people
        // the chain names are still told, so the gap is seen. They can reject
        // it; approving needs the org to change.
        None => {
            let index = record.routing.levels.iter().position(|level| !level.people.is_empty()).or(
                if record.routing.levels.is_empty() {
                    None
                } else {
                    Some(0)
                },
            );
            index
                .map(|index| {
                    let mut routing = record.routing.clone();
                    let level = &mut routing.levels[index];
                    if level.people.is_empty() {
                        level.role_covers = true;
                    } else {
                        level.covering = level.people.clone();
                    }
                    notices_for_level(context.org, &record, &routing, index, false)
                })
                .unwrap_or_default()
        }
    };
    Ok(HeldProposal { record, notices })
}

fn forbidden_reason(reason: ForbiddenReason) -> String {
    match reason {
        ForbiddenReason::Listed => "it is forbidden".to_string(),
        ForbiddenReason::CatchAll => "the connector forbids every non-read-only tool".to_string(),
        ForbiddenReason::Unlisted => "no tier of the policy lists it".to_string(),
    }
}

#[cfg(test)]
mod tests;
