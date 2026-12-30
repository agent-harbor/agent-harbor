// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Manager decision framework — the *decide* half of the Manager Agent.
//!
//! This module implements Manager-Decision-Making **M0**: assembling the
//! per-situation prompt + context, surfacing decision points, and yielding a
//! chosen [`ManagerAction`]. It deliberately stops at the *decision*: actually
//! carrying the action out (delivering a message through
//! [`Session::deliver`](ah_running_agent::session::Session::deliver)) is **M1**
//! and lives elsewhere.
//!
//! The behavior is specified in:
//! - `specs/Manager-Agent.md` §Manager Decision-Making and Autonomy
//! - `specs/Manager-Agent-Invocations.md` (the situation → template →
//!   injected-context contract)
//! - `milestones/Manager-Decision-Making.milestones.org` §M0
//!
//! # Pieces
//!
//! - [`ManagerSituation`] — the invocation situations, each bound to an
//!   overridable `ah-lib/agents/manager/<Situation>.md` template.
//! - [`DecisionPoint`] — what woke the Manager: a session **parked** on a
//!   feedback request (`SessionAwaitingInput`) *or* an implementer that simply
//!   **ended its turn** with a report. Both are surfaced (deliverable 3).
//! - [`DecisionContext`] — the system-assembled context injected into a
//!   template (plan, implementer messages, outstanding requests + bias,
//!   instructions inbox, available CLI tools, and the project **spec root**).
//! - [`PromptAssembler`] — loads the shared prefix + the situation body via the
//!   [`AhLib`](ah_lib_loader::AhLib) resolver and fills the `{{VARS}}`,
//!   cache-efficiently (static body first, injected context last).
//! - [`ManagerAction`] — the typed decision parsed from the Manager's response.
//! - [`AuthoritativeRequirements`] — the *reading* mechanism for the project
//!   spec files (`Authoritative-Requirements.md` + `:origin: developer`
//!   features); only the spec-root **location** is injected, never the content.
//! - [`ConsentBoundary`] — the consent/safety configuration governing which
//!   decisions/questions the Manager may act on vs. defer to the human.
//! - [`AutonomyCurve`] — the pure, configurable autonomy-bias curve (MDM M2):
//!   the effective bias for a decision is a function of the elapsed time since
//!   its feedback request was created. The system evaluates it per outstanding
//!   request and injects the result as `{{AUTONOMY_BIAS}}`; the curve never
//!   reads a wall clock (elapsed time is passed in), keeping it deterministic.
//! - [`DecisionFramework`] — ties the above together: pick the situation from a
//!   [`DecisionPoint`], assemble the prompt, ask the [`ManagerLlm`] boundary,
//!   parse the response into a [`ManagerAction`], and clamp it to the consent
//!   boundary.
//! - [`ChannelClassification`] / [`ChannelDecisionFramework`] (MDM M5) — the
//!   *decide* half for inbound channel messages: from the dispatcher's existing
//!   classification (conversation unit, shaped context, platform, sender +
//!   RBAC scope, outbound affordance, pinned workspace / reachable workspaces),
//!   select the parametric [`ChannelMessage`](ManagerSituation::ChannelMessage)
//!   template for workspace-pinned messages or
//!   [`PersonalAssistantMessage`](ManagerSituation::PersonalAssistantMessage)
//!   for private DMs, inject the parametric `{{VARS}}`, and yield a
//!   [`ManagerAction`]. No new per-platform prompt forks.
//! - [`PersonalAssistantRole`] (MDM M5) — the distinct DM handler
//!   (list-workspaces + dispatch-sub-prompt + persistent pinned-workspace) that
//!   disambiguates which workspace a private DM concerns and then acts in it,
//!   per `External-Conversation-Routing.md` (it "can't be the same handler" as
//!   the workspace-pinned path).
//! - [`RecommendationEngine`] / [`WebResearch`] (MDM M3) — a heavy-web-research
//!   recommendation for a user-feedback question, produced on a configurable
//!   [`RecommendationTiming`] (immediate / on UI gesture / after elapsed time,
//!   all pure/deterministic). When the Manager later acts it follows its own
//!   recommendation, else it researches at that point; the M2
//!   `has_recommendation` flag prevents redoing the research. The web-research
//!   surface is a mockable seam ([`WebResearch`]), driven by
//!   [`ScriptedWebResearch`] in tests — never live web.
//!
//! # Determinism
//!
//! The only non-deterministic seam is the LLM, modelled by the [`ManagerLlm`]
//! trait. Tests drive it with scripted responses ([`ScriptedManagerLlm`]) —
//! never a live provider — mirroring the LLM API Proxy / mock-agent scenario
//! mechanism used by the higher-layer harnesses.

mod action;
mod authoritative;
pub(crate) mod autonomy;
mod boundary;
mod channel;
mod context;
mod draft_inputs;
mod framework;
mod llm;
mod personal_assistant;
mod prompt;
mod recommendation;
mod situation;
pub mod timing;

pub use action::{ManagerAction, ManagerActionKind, ParseActionError};
pub use authoritative::{AuthoritativeRequirements, AuthoritativeRequirementsError};
pub use autonomy::AutonomyCurve;
pub use boundary::{ConsentBoundary, ConsentDecision, consent_boundary_from_categories};
pub use channel::{
    AuthorizationScope, ChannelClassification, ChannelDecisionError, ChannelDecisionFramework,
    ChannelDecisionOutcome, ChannelRouting, ChannelSharedContext, ConversationUnit,
    OutboundAffordance, ReachableWorkspace, RelatedSession, WorkspacePin,
};
pub use context::{
    DecisionContext, DecisionPoint, ImplementerState, OutstandingRequest, QuestionGate,
};
pub use draft_inputs::{
    DEFAULT_OPERATOR_ANSWERS, DraftInputError, OperatorAnswer, answered_by_operator,
    read_operator_answers, session_status_of,
};
pub use framework::{DecisionError, DecisionFramework, DecisionOutcome};
pub use llm::{
    ConversationReply, HttpManagerLlm, ManagerLlm, ManagerLlmError, NoTurnObserver,
    ScriptedManagerLlm, TurnObserver,
};
pub use personal_assistant::{
    DmResolution, DmWorkspacePinStore, InMemoryDmWorkspacePinStore, InMemoryWorkspaceDirectory,
    PersonalAssistantError, PersonalAssistantRole, RecordingSubPromptDispatcher,
    SubPromptDispatcher, WorkspaceDirectory,
};
pub use prompt::{AssembledPrompt, PromptAssembler, PromptError};
pub use recommendation::{
    Recommendation, RecommendationEngine, RecommendationOutcome, RecommendationTiming,
    ResearchQuery, ScriptedWebResearch, WebResearch, WebResearchError,
};
pub use situation::ManagerSituation;
pub use timing::{
    AutoAnswerTiming, CacheDeadline, DeadlineConfidence, DeadlineEvaluation, DeadlineStep,
    DecisionTimes, Evaluation, EvaluationReason, UnknownAutoAnswerTiming, deadline_step,
    evaluation_at, fire_margin,
};
