// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-Agent and Human Messaging (Session-Sharing **M3**).
//!
//! This module is the **outbound directory and governance** layer that sits on
//! top of the M0-M2 attributed-delivery mechanism (`Session::deliver_as`, the
//! participant model, the channel-participant attribution). It lets an agent
//! reach an agent — or, subject to policy, a person — that owns a resource it
//! lacks, addressed by responsibility/capability rather than only by session id.
//!
//! It is deliberately **pure** (no I/O, no async, no server state) so it is
//! unit-testable in isolation and can be driven from the CLI, the REST server,
//! and the scenario harness alike. The four concerns it owns:
//!
//! 1. **Recipient addressing** — [`RecipientDescriptor`] and [`parse_recipient`]
//!    parse the CLI descriptor forms (`by_id` / `by_capability` /
//!    `by_responsibility` / `by_role`) that `ah agent command message` accepts.
//! 2. **The recipient directory** — [`Directory`] composes the *existing*
//!    sources of truth (the task session DAG, executor capability advertisement
//!    from `ah_domain_types::executor_features`, org-context roles, and
//!    registered standing/service agents) and [`Directory::resolve`] resolves a
//!    descriptor to concrete [`ResolvedRecipient`]s. It introduces **no parallel
//!    registry** — every source is a snapshot of a system that already exists.
//! 3. **Policy** — [`evaluate_message_policy`] scopes messaging to org-context
//!    request categories, holds under-granted / advisory / human / production
//!    sends for an approver or the Manager, and rejects budget / depth / fan-out
//!    runaways.
//! 4. **Request/response plumbing** — [`CrossAgentRequest`] carries a
//!    `correlation_id` tying a reply to its request, and
//!    [`resolve_await_timeout`] maps the requester's autonomy level to the
//!    fallback taken when no reply arrives.
//!
//! See `specs/Public/Cross-Agent-Messaging.md`.

use std::fmt;

use ah_domain_types::executor_features::FeatureDescriptor;
use serde::{Deserialize, Serialize};

use crate::types::{Participant, ParticipantKind, ParticipantOrigin, ParticipantTrust};

// ---------------------------------------------------------------------------
// Recipient addressing
// ---------------------------------------------------------------------------

/// A directory **recipient descriptor** — the parsed form of the `<recipient>`
/// argument to `ah agent command message`. Resolved by the [`Directory`] to a
/// concrete target. See `Cross-Agent-Messaging.md` §"The Recipient Directory and
/// Addressing".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecipientDescriptor {
    /// `id:<session_id | ah_user_id>` — an explicit session or user identity.
    ById { id: String },
    /// `os=windows`, `hardware=fpga`, `engines=chromium` — a capability query
    /// matched against executor capability advertisement.
    ByCapability { query: CapabilityQuery },
    /// `staging-deploy`, `payments-subsystem`, `on-call` — a responsibility
    /// label registered by a standing/service agent (or an org responsibility).
    ByResponsibility { label: String },
    /// `role:product-owner`, `role:sre@project` — an org-context role, optionally
    /// scoped to a project.
    ByRole {
        org_role: String,
        project: Option<String>,
    },
}

/// A `key=value` capability query (e.g. `os=windows`). Matched against an
/// executor's advertised [`FeatureDescriptor`]s: it matches when the descriptor's
/// feature name is exactly `"{key}.{value}"` (the canonical vocabulary encodes OS
/// / VM / container capabilities this way — `os.windows`, `vm.kvm`, …) **or** the
/// descriptor carries an attribute named `key` whose value equals, or whose array
/// contains, `value` (the `browser.automation` `engines: [chromium, …]` form).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityQuery {
    pub key: String,
    pub value: String,
}

impl CapabilityQuery {
    /// True when `feature` satisfies this query.
    pub fn matches_descriptor(&self, feature: &FeatureDescriptor) -> bool {
        // Rule (a): the feature name encodes the value (`os.windows`).
        let dotted = format!("{}.{}", self.key, self.value);
        if feature.name.as_str().eq_ignore_ascii_case(&dotted) {
            return true;
        }
        // Rule (b): an attribute named `key` equals or contains `value`.
        if let Some(attr) = feature.attributes.get(&self.key) {
            return json_value_matches(attr, &self.value);
        }
        false
    }
}

/// True when a JSON attribute value equals, or (for arrays) contains, `needle`
/// (string comparison, case-insensitive for scalars).
fn json_value_matches(value: &serde_json::Value, needle: &str) -> bool {
    match value {
        serde_json::Value::String(s) => s.eq_ignore_ascii_case(needle),
        serde_json::Value::Bool(b) => b.to_string().eq_ignore_ascii_case(needle),
        serde_json::Value::Number(n) => n.to_string() == needle,
        serde_json::Value::Array(items) => items.iter().any(|it| json_value_matches(it, needle)),
        _ => false,
    }
}

/// Why a `<recipient>` descriptor failed to parse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecipientParseError {
    /// The descriptor was empty or whitespace-only.
    Empty,
    /// A `key=value` capability descriptor had an empty key or value.
    MalformedCapability(String),
    /// A `role:` descriptor had an empty role.
    MalformedRole(String),
}

impl fmt::Display for RecipientParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RecipientParseError::Empty => write!(f, "empty recipient descriptor"),
            RecipientParseError::MalformedCapability(s) => {
                write!(
                    f,
                    "malformed capability descriptor: {s:?} (expected key=value)"
                )
            }
            RecipientParseError::MalformedRole(s) => {
                write!(f, "malformed role descriptor: {s:?} (expected role:<name>)")
            }
        }
    }
}

impl std::error::Error for RecipientParseError {}

/// Parse a `<recipient>` argument into a [`RecipientDescriptor`].
///
/// Grammar (first match wins):
/// - `id:<x>`                → [`RecipientDescriptor::ById`]
/// - `role:<name>[@project]` → [`RecipientDescriptor::ByRole`]
/// - `<key>=<value>`         → [`RecipientDescriptor::ByCapability`]
/// - anything else           → [`RecipientDescriptor::ByResponsibility`]
pub fn parse_recipient(input: &str) -> Result<RecipientDescriptor, RecipientParseError> {
    let s = input.trim();
    if s.is_empty() {
        return Err(RecipientParseError::Empty);
    }

    if let Some(rest) = s.strip_prefix("id:") {
        let id = rest.trim();
        if id.is_empty() {
            return Err(RecipientParseError::MalformedRole(s.to_string()));
        }
        return Ok(RecipientDescriptor::ById { id: id.to_string() });
    }

    if let Some(rest) = s.strip_prefix("role:") {
        let rest = rest.trim();
        if rest.is_empty() {
            return Err(RecipientParseError::MalformedRole(s.to_string()));
        }
        let (org_role, project) = match rest.split_once('@') {
            Some((role, project)) => (role.trim(), Some(project.trim().to_string())),
            None => (rest, None),
        };
        if org_role.is_empty() {
            return Err(RecipientParseError::MalformedRole(s.to_string()));
        }
        return Ok(RecipientDescriptor::ByRole {
            org_role: org_role.to_string(),
            project: project.filter(|p| !p.is_empty()),
        });
    }

    // A `key=value` capability query. Guard against a bare `=` or an empty side.
    if let Some((key, value)) = s.split_once('=') {
        let key = key.trim();
        let value = value.trim();
        if key.is_empty() || value.is_empty() {
            return Err(RecipientParseError::MalformedCapability(s.to_string()));
        }
        return Ok(RecipientDescriptor::ByCapability {
            query: CapabilityQuery {
                key: key.to_string(),
                value: value.to_string(),
            },
        });
    }

    Ok(RecipientDescriptor::ByResponsibility {
        label: s.to_string(),
    })
}

// ---------------------------------------------------------------------------
// The recipient directory
// ---------------------------------------------------------------------------

/// A capability-bearing agent discovered through executor capability
/// advertisement (Executor-Enrollment §6.8). `features` is the executor's
/// advertised feature set — the same vocabulary the scheduler matches for
/// placement.
#[derive(Clone, Debug, PartialEq)]
pub struct CapabilityAgent {
    pub session_id: String,
    pub display_name: String,
    pub features: Vec<FeatureDescriptor>,
    /// Whether the agent is currently reachable (resumable / startable). An
    /// unreachable agent is omitted from resolution.
    pub reachable: bool,
}

/// A standing subsystem / deployment / service agent that registered a
/// responsibility label when it was configured (a Delegated Agent's `purpose`,
/// a Scheduled-Task owner, or an explicit directory entry).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StandingAgent {
    pub session_id: String,
    pub display_name: String,
    pub responsibility: String,
    /// True when this agent owns a live production resource (a deployment). Used
    /// by policy to default such recipients to the approval gate.
    pub production: bool,
    pub reachable: bool,
}

/// A peer session in the same task DAG (`GET /api/v1/tasks/{id}/sessions`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskPeer {
    pub session_id: String,
    pub display_name: String,
    pub reachable: bool,
}

/// An org member resolved through Organizational Context (roles / escalation
/// chains). Reached via Notification Routing on their bound channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrgMember {
    pub ah_user_id: String,
    pub display_name: String,
    pub roles: Vec<String>,
    pub responsibilities: Vec<String>,
    /// Bound channel platform (`slack`, `telegram`, `email`, …), if any.
    pub channel: Option<String>,
    pub reachable: bool,
}

/// The recipient directory: a composed snapshot of the existing capability and
/// org sources. It is **not** a parallel registry of truth — each field is a
/// projection of a system that already exists.
#[derive(Clone, Debug, Default)]
pub struct Directory {
    pub capability_agents: Vec<CapabilityAgent>,
    pub standing_agents: Vec<StandingAgent>,
    pub task_peers: Vec<TaskPeer>,
    pub org_members: Vec<OrgMember>,
}

/// What a descriptor resolved to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedTarget {
    /// An agent session (a capability agent, standing owner, or task peer).
    AgentSession {
        session_id: String,
        /// True when the resolved agent owns a live production resource.
        production: bool,
    },
    /// A person reached via Notification Routing.
    Human {
        ah_user_id: String,
        role: Option<String>,
        channel: Option<String>,
    },
}

/// One resolved recipient.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedRecipient {
    pub target: ResolvedTarget,
    pub display_name: String,
}

impl ResolvedRecipient {
    /// True when this recipient is a person.
    pub fn is_human(&self) -> bool {
        matches!(self.target, ResolvedTarget::Human { .. })
    }

    /// The [`RecipientClass`] used by [`evaluate_message_policy`].
    pub fn recipient_class(&self) -> RecipientClass {
        match &self.target {
            ResolvedTarget::Human { .. } => RecipientClass::Human,
            ResolvedTarget::AgentSession {
                production: true, ..
            } => RecipientClass::ProductionOwnerAgent,
            ResolvedTarget::AgentSession { .. } => RecipientClass::ResourceAgent,
        }
    }
}

impl Directory {
    /// Resolve a descriptor to the set of concrete, **reachable** recipients.
    ///
    /// Multiple matches (two Windows builders, an escalation chain of people) are
    /// all returned in stable source order, per the spec's "return the set for
    /// the agent to choose" rule. Unreachable — and, for `by_role`/`by_capability`
    /// without a match, unauthorized — recipients are simply absent.
    pub fn resolve(&self, descriptor: &RecipientDescriptor) -> Vec<ResolvedRecipient> {
        let mut out = Vec::new();
        match descriptor {
            RecipientDescriptor::ById { id } => {
                // A session id matches an agent; an ah_user_id matches a person.
                for a in &self.capability_agents {
                    if a.reachable && a.session_id == *id {
                        out.push(agent_recipient(&a.session_id, &a.display_name, false));
                    }
                }
                for a in &self.standing_agents {
                    if a.reachable && a.session_id == *id {
                        out.push(agent_recipient(
                            &a.session_id,
                            &a.display_name,
                            a.production,
                        ));
                    }
                }
                for p in &self.task_peers {
                    if p.reachable && p.session_id == *id {
                        out.push(agent_recipient(&p.session_id, &p.display_name, false));
                    }
                }
                for m in &self.org_members {
                    if m.reachable && m.ah_user_id == *id {
                        out.push(human_recipient(m, None));
                    }
                }
            }
            RecipientDescriptor::ByCapability { query } => {
                for a in &self.capability_agents {
                    if a.reachable && a.features.iter().any(|f| query.matches_descriptor(f)) {
                        out.push(agent_recipient(&a.session_id, &a.display_name, false));
                    }
                }
            }
            RecipientDescriptor::ByResponsibility { label } => {
                for a in &self.standing_agents {
                    if a.reachable && a.responsibility.eq_ignore_ascii_case(label) {
                        out.push(agent_recipient(
                            &a.session_id,
                            &a.display_name,
                            a.production,
                        ));
                    }
                }
                for m in &self.org_members {
                    if m.reachable
                        && m.responsibilities.iter().any(|r| r.eq_ignore_ascii_case(label))
                    {
                        out.push(human_recipient(m, None));
                    }
                }
            }
            RecipientDescriptor::ByRole { org_role, .. } => {
                for m in &self.org_members {
                    if m.reachable && m.roles.iter().any(|r| r.eq_ignore_ascii_case(org_role)) {
                        out.push(human_recipient(m, Some(org_role.clone())));
                    }
                }
            }
        }
        out
    }
}

fn agent_recipient(session_id: &str, display_name: &str, production: bool) -> ResolvedRecipient {
    ResolvedRecipient {
        target: ResolvedTarget::AgentSession {
            session_id: session_id.to_string(),
            production,
        },
        display_name: display_name.to_string(),
    }
}

fn human_recipient(member: &OrgMember, role: Option<String>) -> ResolvedRecipient {
    ResolvedRecipient {
        target: ResolvedTarget::Human {
            ah_user_id: member.ah_user_id.clone(),
            role: role.or_else(|| member.roles.first().cloned()),
            channel: member.channel.clone(),
        },
        display_name: member.display_name.clone(),
    }
}

// ---------------------------------------------------------------------------
// Policy and governance
// ---------------------------------------------------------------------------

/// The stakes class of a recipient, deciding the default gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecipientClass {
    /// A capability/resource agent (build/test on another OS, etc.) — low stakes.
    ResourceAgent,
    /// A peer in the same task DAG.
    TaskPeer,
    /// An agent that owns a live production resource (a deployment).
    ProductionOwnerAgent,
    /// A person.
    Human,
}

impl RecipientClass {
    /// True when reaching this recipient defaults to the approval (advisory)
    /// gate: a human, or a production-owning agent.
    pub fn defaults_to_approval(self) -> bool {
        matches!(
            self,
            RecipientClass::Human | RecipientClass::ProductionOwnerAgent
        )
    }
}

/// The inputs to [`evaluate_message_policy`].
#[derive(Clone, Debug)]
pub struct MessagePolicyInput {
    /// The org-context request category the send is scoped to, if named.
    pub category: Option<String>,
    /// The request categories the sending session is permitted to invoke.
    pub granted_categories: Vec<String>,
    /// The recipient's stakes class.
    pub recipient_class: RecipientClass,
    /// `--advisory`: force the recipient-side approval gate regardless of class.
    pub advisory: bool,
    /// Remaining per-session `cross_agent_message` budget (0 → exhausted).
    pub budget_remaining: u32,
    /// Current chain depth and the cap (depth `>= max` rejects).
    pub depth: u32,
    pub max_depth: u32,
    /// Messages already fanned out this hop and the cap.
    pub fanout: u32,
    pub max_fanout: u32,
    /// Whether the recipient is across a trust boundary (delivered untrusted).
    pub cross_trust_boundary: bool,
}

/// Who a held send is routed to for approval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalRoute {
    /// An explicit approver (the responsible human / an autonomy policy).
    Approver,
    /// The Manager, which holds the escalation chain and consent boundary.
    Manager,
}

/// Why a send is held for approval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldReason {
    /// The sender lacks the grant for the named request category.
    UnderGranted,
    /// `--advisory` forced the gate.
    Advisory,
    /// The recipient is a person (agent→human contact routes through approval).
    HumanRecipient,
    /// The recipient owns a live production resource.
    ProductionRecipient,
}

/// Why a send is rejected outright.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectReason {
    /// The per-session `cross_agent_message` budget is exhausted.
    BudgetExhausted,
    /// The chain depth cap was reached (runaway loop guard).
    DepthCapExceeded,
    /// The per-hop fan-out cap was reached.
    FanoutCapExceeded,
}

/// The outcome of [`evaluate_message_policy`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PolicyDecision {
    /// Deliver directly with the given trust framing.
    Deliver { trust: ParticipantTrust },
    /// Hold as a proposal and route to an approver / the Manager.
    HoldForApproval {
        route: ApprovalRoute,
        reason: HoldReason,
    },
    /// Reject the send (a runaway-chain guard tripped).
    Reject { reason: RejectReason },
}

/// Evaluate the messaging policy for one send (`Cross-Agent-Messaging.md`
/// §"Policy and Governance"). Order of precedence:
///
/// 1. **Runaway guards** first — an exhausted budget / depth / fan-out cap is a
///    hard reject regardless of everything else.
/// 2. **Under-granted category** → held and routed to the **Manager** (mirrors
///    the org spec's under-granted-instruction behavior; not silently sent).
/// 3. **`--advisory`** → held for an **approver**.
/// 4. **Human / production recipient** → held for an **approver** (the default
///    approval gate for such recipients).
/// 5. Otherwise **deliver**, `Untrusted` across a trust boundary else `Trusted`.
pub fn evaluate_message_policy(input: &MessagePolicyInput) -> PolicyDecision {
    if input.budget_remaining == 0 {
        return PolicyDecision::Reject {
            reason: RejectReason::BudgetExhausted,
        };
    }
    if input.max_depth > 0 && input.depth >= input.max_depth {
        return PolicyDecision::Reject {
            reason: RejectReason::DepthCapExceeded,
        };
    }
    if input.max_fanout > 0 && input.fanout >= input.max_fanout {
        return PolicyDecision::Reject {
            reason: RejectReason::FanoutCapExceeded,
        };
    }

    // Under-granted category: recorded + routed to the Manager, never dropped
    // and never silently sent.
    if let Some(category) = &input.category {
        let granted = input.granted_categories.iter().any(|g| g == category);
        if !granted {
            return PolicyDecision::HoldForApproval {
                route: ApprovalRoute::Manager,
                reason: HoldReason::UnderGranted,
            };
        }
    }

    if input.advisory {
        return PolicyDecision::HoldForApproval {
            route: ApprovalRoute::Approver,
            reason: HoldReason::Advisory,
        };
    }

    match input.recipient_class {
        RecipientClass::Human => {
            return PolicyDecision::HoldForApproval {
                route: ApprovalRoute::Approver,
                reason: HoldReason::HumanRecipient,
            };
        }
        RecipientClass::ProductionOwnerAgent => {
            return PolicyDecision::HoldForApproval {
                route: ApprovalRoute::Approver,
                reason: HoldReason::ProductionRecipient,
            };
        }
        RecipientClass::ResourceAgent | RecipientClass::TaskPeer => {}
    }

    PolicyDecision::Deliver {
        trust: if input.cross_trust_boundary {
            ParticipantTrust::Untrusted
        } else {
            ParticipantTrust::Trusted
        },
    }
}

// ---------------------------------------------------------------------------
// Request / response plumbing
// ---------------------------------------------------------------------------

/// An outbound cross-agent message request, produced by `ah agent command
/// message` and carried through resolution / policy / dispatch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrossAgentRequest {
    /// Ties a reply back to this request (Session-Lifecycle Dormant-awaiting).
    pub correlation_id: String,
    /// The requesting session id.
    pub from_session: String,
    /// The recipient descriptor, as parsed.
    pub recipient: RecipientDescriptor,
    /// The message body.
    pub body: String,
    /// `--await`: park for a reply.
    pub await_reply: bool,
    /// `--category`: the org-context request category, if named.
    pub category: Option<String>,
    /// `--advisory`: force the recipient-side approval gate.
    pub advisory: bool,
    /// The chain **hop depth** of this request — how many cross-agent hops
    /// preceded it (0 for a message an agent originates itself). Threaded so the
    /// server's runaway-loop guard ([`evaluate_message_policy`]'s depth cap) sees
    /// the *real* chain depth rather than a hardcoded constant: each onward
    /// cross-agent dispatch increments it, so an agent→agent→… loop eventually
    /// trips `RejectReason::DepthCapExceeded`.
    #[serde(default)]
    pub hop_depth: u32,
}

impl CrossAgentRequest {
    /// Build a request with a freshly minted correlation id.
    pub fn new(
        from_session: impl Into<String>,
        recipient: RecipientDescriptor,
        body: impl Into<String>,
    ) -> Self {
        Self {
            correlation_id: new_correlation_id(),
            from_session: from_session.into(),
            recipient,
            body: body.into(),
            await_reply: false,
            category: None,
            advisory: false,
            hop_depth: 0,
        }
    }
}

/// Mint a fresh correlation id for a cross-agent request/reply pair.
pub fn new_correlation_id() -> String {
    format!("xam-{}", uuid::Uuid::new_v4())
}

/// The requester's autonomy level, deciding the timeout fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutonomyLevel {
    /// Proceed on the agent's own judgement when no reply arrives.
    High,
    /// Escalate to the Manager for a decision.
    Medium,
    /// Stop and wait for a human rather than guessing.
    Low,
}

/// What the requester does when an awaited reply times out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutonomyFallback {
    /// Continue without the reply (the request becomes fire-and-forget).
    ProceedWithoutReply,
    /// Escalate the unanswered request to the Manager.
    EscalateToManager,
    /// Abort the parked turn and surface a human feedback request.
    AwaitHuman,
}

/// Map the requester's autonomy level to the timeout fallback — the reply never
/// arriving must never hang the session (`Cross-Agent-Messaging.md`
/// §"Request/response vs. fire-and-forget").
pub fn resolve_await_timeout(autonomy: AutonomyLevel) -> AutonomyFallback {
    match autonomy {
        AutonomyLevel::High => AutonomyFallback::ProceedWithoutReply,
        AutonomyLevel::Medium => AutonomyFallback::EscalateToManager,
        AutonomyLevel::Low => AutonomyFallback::AwaitHuman,
    }
}

// ---------------------------------------------------------------------------
// Participant construction (the PeerAgent / human-reply seams)
// ---------------------------------------------------------------------------

/// Build the [`Participant`] a cross-agent message is delivered *as* to an agent
/// recipient — a [`ParticipantKind::PeerAgent`] carrying the requester's session
/// id as `origin.peer_session_id`, so the recipient sees `[from: <sender>
/// (agent)]` (or an untrusted `<participant_message>` envelope across a trust
/// boundary). This realizes the `deliver_as(from: kind:"agent")` seam M2 flagged.
pub fn peer_agent_sender(
    from_session_id: impl Into<String>,
    display_name: impl Into<String>,
    trust: ParticipantTrust,
) -> Participant {
    let session_id = from_session_id.into();
    Participant {
        participant_id: session_id.clone(),
        kind: ParticipantKind::PeerAgent,
        display_name: display_name.into(),
        ah_user_id: None,
        trust,
        origin: ParticipantOrigin {
            channel: None,
            platform_handle: None,
            peer_session_id: Some(session_id),
        },
    }
}

/// Build the [`Participant`] a **human recipient's reply** returns *as* into the
/// requesting session — an attributed [`ParticipantKind::ChannelParticipant`]
/// (reusing M2's channel-participant attribution), tagged with the channel the
/// reply came back on. A reply under the person's org role is `Trusted`.
pub fn human_reply_sender(
    ah_user_id: Option<String>,
    display_name: impl Into<String>,
    channel: Option<String>,
    trust: ParticipantTrust,
) -> Participant {
    let display = display_name.into();
    Participant {
        participant_id: ah_user_id.clone().unwrap_or_else(|| display.clone()),
        kind: ParticipantKind::ChannelParticipant,
        display_name: display,
        ah_user_id,
        trust,
        origin: ParticipantOrigin {
            channel,
            platform_handle: None,
            peer_session_id: None,
        },
    }
}

// ---------------------------------------------------------------------------
// Audit
// ---------------------------------------------------------------------------

/// A recorded step in a cross-agent exchange, kept on **both** sides so "who
/// asked whom for what, and why it was allowed" is answerable after the fact.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrossAgentAuditAction {
    /// The requester sent (or attempted) the message.
    Sent,
    /// Policy held the send for approval.
    HeldForApproval,
    /// The message was delivered to the recipient.
    Delivered,
    /// The recipient replied.
    Replied,
    /// The awaited reply timed out; the autonomy fallback ran.
    TimedOut,
    /// Policy rejected the send (a runaway guard tripped).
    Rejected,
}

/// One audit record for a cross-agent exchange.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrossAgentAuditRecord {
    pub action: CrossAgentAuditAction,
    pub correlation_id: String,
    pub from_session: String,
    /// A short human-readable recipient summary (descriptor or resolved id).
    pub recipient_summary: String,
    pub category: Option<String>,
    /// The grant that authorized the send, when one applied.
    pub authorizing_grant: Option<String>,
    pub timestamp: u64,
}

impl CrossAgentAuditRecord {
    /// Build an audit record.
    pub fn new(
        action: CrossAgentAuditAction,
        correlation_id: impl Into<String>,
        from_session: impl Into<String>,
        recipient_summary: impl Into<String>,
        timestamp: u64,
    ) -> Self {
        Self {
            action,
            correlation_id: correlation_id.into(),
            from_session: from_session.into(),
            recipient_summary: recipient_summary.into(),
            category: None,
            authorizing_grant: None,
            timestamp,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::executor_features::{
        FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
    };
    use std::collections::BTreeMap;

    fn feature(name: &str, attributes: BTreeMap<String, serde_json::Value>) -> FeatureDescriptor {
        FeatureDescriptor {
            name: FeatureName::new(name).unwrap(),
            version: "1.0.0".to_string(),
            attributes,
            scope: FeatureScope::SystemWide,
            health: FeatureHealth::Available,
        }
    }

    fn os_feature(os: &str) -> FeatureDescriptor {
        feature(&format!("os.{os}"), BTreeMap::new())
    }

    #[test]
    fn parse_recipient_covers_every_descriptor_form() {
        assert_eq!(
            parse_recipient("id:sess-1").unwrap(),
            RecipientDescriptor::ById {
                id: "sess-1".to_string()
            }
        );
        assert_eq!(
            parse_recipient("os=windows").unwrap(),
            RecipientDescriptor::ByCapability {
                query: CapabilityQuery {
                    key: "os".to_string(),
                    value: "windows".to_string()
                }
            }
        );
        assert_eq!(
            parse_recipient("staging-deploy").unwrap(),
            RecipientDescriptor::ByResponsibility {
                label: "staging-deploy".to_string()
            }
        );
        assert_eq!(
            parse_recipient("role:product-owner").unwrap(),
            RecipientDescriptor::ByRole {
                org_role: "product-owner".to_string(),
                project: None
            }
        );
        assert_eq!(
            parse_recipient("role:sre@payments").unwrap(),
            RecipientDescriptor::ByRole {
                org_role: "sre".to_string(),
                project: Some("payments".to_string())
            }
        );
        assert!(matches!(
            parse_recipient("   "),
            Err(RecipientParseError::Empty)
        ));
        assert!(matches!(
            parse_recipient("os="),
            Err(RecipientParseError::MalformedCapability(_))
        ));
    }

    #[test]
    fn capability_query_matches_feature_name_and_attribute() {
        let q = CapabilityQuery {
            key: "os".to_string(),
            value: "windows".to_string(),
        };
        assert!(q.matches_descriptor(&os_feature("windows")));
        assert!(!q.matches_descriptor(&os_feature("linux")));

        // Attribute-array form: engines=chromium against browser.automation.
        let mut attrs = BTreeMap::new();
        attrs.insert(
            "engines".to_string(),
            serde_json::json!(["chromium", "firefox"]),
        );
        let browser = feature("browser.automation", attrs);
        let q2 = CapabilityQuery {
            key: "engines".to_string(),
            value: "chromium".to_string(),
        };
        assert!(q2.matches_descriptor(&browser));
    }

    #[test]
    fn policy_budget_and_loop_caps_reject_before_anything_else() {
        let base = MessagePolicyInput {
            category: None,
            granted_categories: vec![],
            recipient_class: RecipientClass::ResourceAgent,
            advisory: false,
            budget_remaining: 5,
            depth: 0,
            max_depth: 4,
            fanout: 0,
            max_fanout: 4,
            cross_trust_boundary: false,
        };
        assert_eq!(
            evaluate_message_policy(&MessagePolicyInput {
                budget_remaining: 0,
                ..base.clone()
            }),
            PolicyDecision::Reject {
                reason: RejectReason::BudgetExhausted
            }
        );
        assert_eq!(
            evaluate_message_policy(&MessagePolicyInput {
                depth: 4,
                ..base.clone()
            }),
            PolicyDecision::Reject {
                reason: RejectReason::DepthCapExceeded
            }
        );
        assert_eq!(
            evaluate_message_policy(&MessagePolicyInput { fanout: 4, ..base }),
            PolicyDecision::Reject {
                reason: RejectReason::FanoutCapExceeded
            }
        );
    }
}
