// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The decision point that woke the Manager and the system-assembled context
//! injected into the situation template.
//!
//! Deliverable 3 (surface both decision points) is realized by
//! [`DecisionPoint`]; deliverable 4 (system-assembled context) by
//! [`DecisionContext`].

use ah_rest_api_contract::{SessionAwaitingInputEvent, SessionDeliverer};

use crate::decision::situation::ManagerSituation;

/// Whether the implementer **parked on a question** or simply **ended its turn
/// with a report** — the two decision points the Manager must be woken for
/// (deliverable 3).
///
/// Per `specs/Manager-Agent.md`: in either case the session would
/// otherwise sit awaiting user action to continue, which is a halt by the
/// Prevented-Halts metric's definition. So both are surfaced to the Manager as
/// decision points; a continue/steer at turn-end is a prevented halt just as
/// much as answering a blocked question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImplementerState {
    /// The implementer opened a feedback request and parked
    /// (`SessionAwaitingInput`), waiting for input. Carries the opening
    /// request id and the question text.
    ParkedOnQuestion {
        /// The feedback-request id that opened the wait (correlates with the
        /// `SessionAwaitingInput` event's `request`).
        request_id: String,
        /// The question the agent asked.
        question: String,
        /// Whether the wait is a question or a permission gate; answering
        /// each needs its own consent flag.
        gate: QuestionGate,
    },
    /// The implementer ended its turn with a normal progress report (no open
    /// question). It would otherwise sit awaiting user action to continue.
    EndedTurn {
        /// The report / last message the implementer produced.
        report: String,
    },
}

/// What a session parked on its question waits on: a question, or a
/// permission gate (an approval of an operation the agent is about to run).
///
/// The two are answered by the same action, `answer_blocking_question`, but
/// each needs its own `--auto-answer` category: `questions` or `permissions`
/// (`specs/Agent-Question-Automation.md` § "Answering a permission gate").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuestionGate {
    /// A question the agent asked.
    Question,
    /// A permission gate, or a wait that may be one.
    Permission,
}

impl ImplementerState {
    /// A short wire tag for the `{{IMPLEMENTER_STATE}}` template variable.
    pub fn tag(&self) -> &'static str {
        match self {
            ImplementerState::ParkedOnQuestion { .. } => "parked-on-question",
            ImplementerState::EndedTurn { .. } => "ended-turn",
        }
    }
}

/// What woke the Manager. Carries the implementer's state and the recent
/// messages that led to it.
///
/// This is the entry point of the framework: [`DecisionPoint::situation`]
/// selects which `ah-lib` template is used, and the context assembler pulls the
/// rest of the injected variables from the surrounding [`DecisionContext`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionPoint {
    /// The implementer's state (parked vs turn-end).
    pub implementer_state: ImplementerState,
    /// The implementer agent's recent messages (chronological).
    pub recent_messages: Vec<String>,
}

impl DecisionPoint {
    /// A session parked on a feedback request.
    pub fn parked(
        request_id: impl Into<String>,
        question: impl Into<String>,
        recent_messages: Vec<String>,
    ) -> Self {
        Self::parked_on(
            QuestionGate::Question,
            request_id,
            question,
            recent_messages,
        )
    }

    /// A session parked on a permission gate: answering it needs the
    /// `permissions` category.
    pub fn parked_on_permission(
        request_id: impl Into<String>,
        question: impl Into<String>,
        recent_messages: Vec<String>,
    ) -> Self {
        Self::parked_on(
            QuestionGate::Permission,
            request_id,
            question,
            recent_messages,
        )
    }

    /// A session parked on a wait of `gate`.
    pub fn parked_on(
        gate: QuestionGate,
        request_id: impl Into<String>,
        question: impl Into<String>,
        recent_messages: Vec<String>,
    ) -> Self {
        Self {
            implementer_state: ImplementerState::ParkedOnQuestion {
                request_id: request_id.into(),
                question: question.into(),
                gate,
            },
            recent_messages,
        }
    }

    /// What the session waits on, when it is parked on its question.
    pub fn gate(&self) -> Option<QuestionGate> {
        match self.implementer_state {
            ImplementerState::ParkedOnQuestion { gate, .. } => Some(gate),
            ImplementerState::EndedTurn { .. } => None,
        }
    }

    /// Build a parked decision point directly from a
    /// [`SessionAwaitingInputEvent`] (the M3 lifecycle event a session emits
    /// when it parks). The event's `request` is the opening feedback-request
    /// id; `question` is the human-readable question text the surrounding
    /// system associates with it.
    ///
    /// This is the seam the loop driver uses to surface a parked session to the
    /// Manager (deliverable 3): the awaiting-input event → a decision point.
    /// The wait is a [`QuestionGate::Question`]: the loop driver parks only on
    /// feedback requests, which are questions. A caller that may hold a
    /// permission gate builds the point with [`Self::parked_on`].
    pub fn from_awaiting_input(
        event: &SessionAwaitingInputEvent,
        question: impl Into<String>,
        recent_messages: Vec<String>,
    ) -> Self {
        let request_id = String::from_utf8_lossy(&event.request).into_owned();
        Self::parked(request_id, question, recent_messages)
    }

    /// The [`SessionDeliverer`] that M1 will stamp on the `SessionResumed`
    /// event when it carries out a Manager decision. Exposed here so the
    /// M0/M1 seam is explicit: M0 chooses the action; M1 delivers it as the
    /// Manager, which is what lets analytics count the prevented halt.
    pub const fn deliverer() -> SessionDeliverer {
        SessionDeliverer::Manager
    }

    /// An implementer that ended its turn with a report.
    pub fn turn_end(report: impl Into<String>, recent_messages: Vec<String>) -> Self {
        Self {
            implementer_state: ImplementerState::EndedTurn {
                report: report.into(),
            },
            recent_messages,
        }
    }

    /// The situation (and hence the template) this decision point maps to.
    ///
    /// A parked question maps to the dedicated
    /// [`AnswerImplementerQuestion`](ManagerSituation::AnswerImplementerQuestion)
    /// situation; a turn-end report maps to the general
    /// [`HeartbeatDecision`](ManagerSituation::HeartbeatDecision) review — both
    /// per the invocation table in `Manager-Agent-Invocations.md`.
    pub fn situation(&self) -> ManagerSituation {
        match self.implementer_state {
            ImplementerState::ParkedOnQuestion { .. } => {
                ManagerSituation::AnswerImplementerQuestion
            }
            ImplementerState::EndedTurn { .. } => ManagerSituation::HeartbeatDecision,
        }
    }
}

/// One outstanding user-feedback request the Manager should be aware of, with
/// the **minimal per-request decision state** that drives the autonomy decision
/// (MDM M2 deliverable 4):
///
/// - *feedback requested + timestamp* — modeled by `created_at_ms` (when the
///   request was opened) from which `elapsed_ms` is derived at each wake, and
/// - *recommendation-provided flag* — `has_recommendation` (M3 populates it; M2
///   only tracks it so the curve can factor it in and M3 avoids redoing work).
///
/// The effective autonomy `bias` is **computed** (MDM M2) by evaluating the
/// configured [`AutonomyCurve`](crate::decision::AutonomyCurve) at `elapsed_ms`
/// — no longer the neutral placeholder MDM M0 accepted. Use
/// [`OutstandingRequest::opened`] to build one and
/// [`OutstandingRequest::refresh`] to re-evaluate the curve at a heartbeat.
///
/// This models the `{{OUTSTANDING_REQUESTS}}` template variable.
#[derive(Debug, Clone, PartialEq)]
pub struct OutstandingRequest {
    /// The feedback-request id.
    pub request_id: String,
    /// The question text.
    pub question: String,
    /// When the feedback request was created, as milliseconds since the
    /// campaign/session epoch. The per-request timestamp of decision state;
    /// `elapsed_ms` is `now_ms - created_at_ms` measured by the system (never a
    /// wall clock inside the pure curve).
    pub created_at_ms: u64,
    /// Milliseconds elapsed since the request was created, as of the last
    /// [`refresh`](OutstandingRequest::refresh) (or construction).
    pub elapsed_ms: u64,
    /// The system-computed effective autonomy bias for this request in
    /// `0.0..=1.0`, produced by evaluating the autonomy curve at `elapsed_ms`
    /// (MDM M2).
    pub bias: f64,
    /// Whether a research-backed recommendation already exists for this request
    /// (the recommendation-provided flag of the per-request state; M3 produces
    /// the recommendation).
    pub has_recommendation: bool,
}

impl OutstandingRequest {
    /// Open a new outstanding request created at `created_at_ms` and evaluate
    /// its effective bias against `curve` as of `now_ms`.
    ///
    /// `elapsed_ms` is `now_ms.saturating_sub(created_at_ms)`; the bias is
    /// `curve.bias_at_ms(elapsed_ms)`. Both timestamps are supplied by the
    /// caller so the computation stays deterministic and clock-free.
    pub fn opened(
        request_id: impl Into<String>,
        question: impl Into<String>,
        created_at_ms: u64,
        now_ms: u64,
        curve: &crate::decision::autonomy::AutonomyCurve,
    ) -> Self {
        let elapsed_ms = now_ms.saturating_sub(created_at_ms);
        Self {
            request_id: request_id.into(),
            question: question.into(),
            created_at_ms,
            elapsed_ms,
            bias: curve.bias_at_ms(elapsed_ms),
            has_recommendation: false,
        }
    }

    /// Re-evaluate the autonomy curve for this request as of `now_ms` (a
    /// heartbeat wake). Recomputes `elapsed_ms` from the recorded
    /// `created_at_ms` and updates `bias` from `curve`. Returns the new bias.
    ///
    /// This is the per-request half of heartbeat-driven revisiting (MDM M2
    /// deliverable 5): each wake advances elapsed time, so the curve yields a
    /// (non-decreasing) effective bias without any state beyond the recorded
    /// creation timestamp.
    pub fn refresh(
        &mut self,
        now_ms: u64,
        curve: &crate::decision::autonomy::AutonomyCurve,
    ) -> f64 {
        self.elapsed_ms = now_ms.saturating_sub(self.created_at_ms);
        self.bias = curve.bias_at_ms(self.elapsed_ms);
        self.bias
    }
}

/// The system-assembled context injected into a situation's template
/// (deliverable 4). Every field maps to one (or more) `{{VARS}}` in the
/// templates; unset fields render as an explicit empty marker so the prompt is
/// never left with a dangling placeholder.
///
/// `spec_root` is the **location** of the project spec files — the Manager
/// reads `Authoritative-Requirements.md` + the `:origin: developer` features
/// from there (deliverable 5); the goals are never injected as content.
#[derive(Debug, Clone, Default)]
pub struct DecisionContext {
    /// The current plan / milestone (`{{CURRENT_PLAN}}`).
    pub plan: Option<String>,
    /// Outstanding feedback requests with elapsed time + computed bias +
    /// recommendation state (`{{OUTSTANDING_REQUESTS}}`).
    pub outstanding_requests: Vec<OutstandingRequest>,
    /// The effective autonomy bias for this wake (`{{AUTONOMY_BIAS}}`), in
    /// `0.0..=1.0`. Computed by evaluating [`autonomy_curve`] at the most
    /// pressing outstanding request's elapsed time (MDM M2); a flat curve
    /// reproduces the MDM M0 fixed value.
    ///
    /// [`autonomy_curve`]: DecisionContext::autonomy_curve
    pub autonomy_bias: f64,
    /// The configured autonomy-bias curve (MDM M2). The system evaluates it per
    /// outstanding request to compute each request's effective bias and this
    /// wake's [`autonomy_bias`](Self::autonomy_bias). Defaults to
    /// [`AutonomyCurve::default_curve`].
    pub autonomy_curve: crate::decision::autonomy::AutonomyCurve,
    /// The instructions inbox contents (`{{INSTRUCTIONS_INBOX}}`).
    pub instructions_inbox: Option<String>,
    /// User preferences (`{{USER_PREFERENCES}}`).
    pub user_preferences: Option<String>,
    /// The available CLI tools (`{{AVAILABLE_CLI_TOOLS}}`), one per entry.
    pub available_cli_tools: Vec<String>,
    /// The project spec-root location (`{{SPEC_ROOT}}`) — where the Manager
    /// reads the authoritative requirements. Only the location is injected.
    pub spec_root: Option<String>,
    /// A short project/workspace summary (`{{PROJECT_SUMMARY}}`).
    pub project_summary: Option<String>,
    /// The Manager Journal directory (`{{MANAGER_JOURNAL_DIR}}`), defaulting to
    /// `.ah/manager-journal` when unset.
    pub manager_journal_dir: Option<String>,
    /// Rolling operator response latency summary (`{{OPERATOR_RESPONSE_LATENCY}}`),
    /// defaulting to `(not measured)` when unset.
    pub operator_response_latency: Option<String>,
    /// Number of concurrent active sessions for the operator (`{{CONCURRENT_USER_SESSIONS}}`),
    /// defaulting to `1` when unset.
    pub concurrent_user_sessions: Option<usize>,
    /// Set when the session's prompt-cache deadline scheduled this
    /// evaluation (`{{CACHE_DEADLINE}}`, `--auto-answer-timing`); `None` on
    /// the elapsed-time schedule.
    pub cache_deadline: Option<crate::decision::timing::DeadlineEvaluation>,
    /// The soft spend warning in effect for the campaign this decision serves
    /// (`specs/Spend-Circuit-Breakers.md` §"Boundary 2", item 2), or `None`
    /// when no scope is between its `soft_warn_percent` and its hard limit.
    /// While it is set the assembled prompt ends with the structured spend
    /// notice ([`crate::spend::with_spend_warning`]).
    pub spend_warning: Option<ah_spend_gate::BudgetWarning>,
    /// The asking session's `ah session status` (`{{SESSION_STATUS}}`), read
    /// from its record by [`session_status_of`](crate::decision::session_status_of).
    /// `None` when the session was not read.
    pub session_status: Option<String>,
    /// The operator's recent answers to the asking session, newest first
    /// (`{{OPERATOR_ANSWERS}}`), read from the feedback store by
    /// [`read_operator_answers`](crate::decision::read_operator_answers).
    /// `None` when the store holding them was not read; an empty list when
    /// it was and holds none.
    pub operator_answers: Option<Vec<crate::decision::OperatorAnswer>>,
}

impl DecisionContext {
    /// A neutral-bias context (bias 0.5) with the given spec root, backed by a
    /// **flat** curve at 0.5 so the effective bias does not vary with time.
    /// Convenience for callers/tests that want the pre-M2 fixed behavior.
    pub fn neutral(spec_root: impl Into<String>) -> Self {
        Self {
            autonomy_bias: 0.5,
            autonomy_curve: crate::decision::autonomy::AutonomyCurve::flat(0.5),
            spec_root: Some(spec_root.into()),
            ..Default::default()
        }
    }

    /// Build a context anchored to the given spec root and autonomy `curve`
    /// (MDM M2). The effective `autonomy_bias` is computed by
    /// [`recompute_bias`](Self::recompute_bias) at `now_ms` from the outstanding
    /// requests (call it after populating `outstanding_requests`).
    pub fn with_curve(
        spec_root: impl Into<String>,
        curve: crate::decision::autonomy::AutonomyCurve,
    ) -> Self {
        Self {
            autonomy_curve: curve,
            autonomy_bias: curve.initial.clamp(0.0, 1.0),
            spec_root: Some(spec_root.into()),
            ..Default::default()
        }
    }

    /// Re-evaluate the autonomy curve for **every** outstanding request as of
    /// `now_ms`, and recompute this wake's effective [`autonomy_bias`] as the
    /// **maximum** per-request bias (the most pressing decision — the one whose
    /// request has waited longest is the one the Manager is most willing to
    /// act on).
    ///
    /// This is the system-side computation of MDM M2 deliverables 3 (compute
    /// per outstanding decision) and 5 (heartbeat-driven revisiting): the loop
    /// driver calls this at each heartbeat with the current time; elapsed time
    /// grows, so each request's bias climbs its curve. With no outstanding
    /// requests the effective bias falls back to the curve's `initial` value.
    ///
    /// [`autonomy_bias`]: Self::autonomy_bias
    pub fn recompute_bias(&mut self, now_ms: u64) -> f64 {
        let curve = self.autonomy_curve;
        let mut effective = curve.initial.clamp(0.0, 1.0);
        for req in &mut self.outstanding_requests {
            let b = req.refresh(now_ms, &curve);
            if b > effective {
                effective = b;
            }
        }
        self.autonomy_bias = effective;
        effective
    }

    /// Render `outstanding_requests` as a compact, deterministic block for the
    /// `{{OUTSTANDING_REQUESTS}}` variable.
    pub(crate) fn render_outstanding(&self) -> String {
        if self.outstanding_requests.is_empty() {
            return "(none)".to_string();
        }
        self.outstanding_requests
            .iter()
            .map(|r| {
                format!(
                    "- id={} elapsed_ms={} bias={:.2} has_recommendation={}: {}",
                    r.request_id, r.elapsed_ms, r.bias, r.has_recommendation, r.question
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Render `operator_answers` for the `{{OPERATOR_ANSWERS}}` variable.
    pub(crate) fn render_operator_answers(&self) -> String {
        match &self.operator_answers {
            None => "(not read)".to_string(),
            Some(answers) => crate::decision::draft_inputs::render_operator_answers(answers),
        }
    }

    /// Render `available_cli_tools` deterministically.
    pub(crate) fn render_tools(&self) -> String {
        if self.available_cli_tools.is_empty() {
            "(none)".to_string()
        } else {
            self.available_cli_tools.join(", ")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parked_maps_to_answer_situation() {
        let dp = DecisionPoint::parked("fr-1", "Which DB?", vec!["msg".into()]);
        assert_eq!(dp.situation(), ManagerSituation::AnswerImplementerQuestion);
        assert_eq!(dp.implementer_state.tag(), "parked-on-question");
    }

    #[test]
    fn awaiting_input_event_becomes_parked_decision_point() {
        let event = SessionAwaitingInputEvent {
            request: b"fr-42".to_vec(),
            timestamp: 123,
        };
        let dp = DecisionPoint::from_awaiting_input(&event, "Which DB?", vec![]);
        assert_eq!(dp.situation(), ManagerSituation::AnswerImplementerQuestion);
        match dp.implementer_state {
            ImplementerState::ParkedOnQuestion { request_id, .. } => {
                assert_eq!(request_id, "fr-42");
            }
            _ => panic!("expected parked"),
        }
        assert_eq!(DecisionPoint::deliverer(), SessionDeliverer::Manager);
    }

    #[test]
    fn turn_end_maps_to_heartbeat_situation() {
        let dp = DecisionPoint::turn_end("Did the thing.", vec![]);
        assert_eq!(dp.situation(), ManagerSituation::HeartbeatDecision);
        assert_eq!(dp.implementer_state.tag(), "ended-turn");
    }

    #[test]
    fn outstanding_renders_deterministically() {
        let mut ctx = DecisionContext::neutral("/repo/specs");
        ctx.outstanding_requests.push(OutstandingRequest {
            request_id: "fr-1".into(),
            question: "Which DB?".into(),
            created_at_ms: 0,
            elapsed_ms: 1000,
            bias: 0.5,
            has_recommendation: false,
        });
        let r = ctx.render_outstanding();
        assert!(r.contains("id=fr-1"));
        assert!(r.contains("bias=0.50"));
    }

    #[test]
    fn opened_request_computes_bias_from_curve() {
        use crate::decision::autonomy::AutonomyCurve;
        let curve = AutonomyCurve::default_curve();
        // Created at t=0, evaluated at t=2h → midpoint of the ramp → 0.5.
        let req = OutstandingRequest::opened("fr-9", "Q?", 0, 2 * 60 * 60 * 1000, &curve);
        assert_eq!(req.elapsed_ms, 2 * 60 * 60 * 1000);
        assert!((req.bias - 0.5).abs() < 1e-9);
        assert!(!req.has_recommendation);
    }

    #[test]
    fn recompute_bias_takes_the_most_pressing_request() {
        use crate::decision::autonomy::AutonomyCurve;
        let curve = AutonomyCurve::default_curve();
        let mut ctx = DecisionContext::with_curve("/repo/specs", curve);
        // A fresh request (still deferring, bias 0.1) and an old one (3h → 0.9).
        ctx.outstanding_requests.push(OutstandingRequest::opened(
            "fr-new",
            "New?",
            3 * 60 * 60 * 1000,
            3 * 60 * 60 * 1000,
            &curve,
        ));
        ctx.outstanding_requests
            .push(OutstandingRequest::opened("fr-old", "Old?", 0, 0, &curve));
        // Evaluate everything at t=3h: fr-new elapsed 0 → 0.1; fr-old elapsed
        // 3h → 0.9. The effective bias is the max (most pressing).
        let effective = ctx.recompute_bias(3 * 60 * 60 * 1000);
        assert!((effective - 0.9).abs() < 1e-9);
        assert!((ctx.autonomy_bias - 0.9).abs() < 1e-9);
    }
}
