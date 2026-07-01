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
/// Per `specs/Public/Manager-Agent.md`: in either case the session would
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
    },
    /// The implementer ended its turn with a normal progress report (no open
    /// question). It would otherwise sit awaiting user action to continue.
    EndedTurn {
        /// The report / last message the implementer produced.
        report: String,
    },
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
        Self {
            implementer_state: ImplementerState::ParkedOnQuestion {
                request_id: request_id.into(),
                question: question.into(),
            },
            recent_messages,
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
/// the per-request state that drives the autonomy decision.
///
/// The bias *computation* is M2; here `bias` is a system-injected input (a
/// neutral placeholder is fine for M0). This models the
/// `{{OUTSTANDING_REQUESTS}}` template variable.
#[derive(Debug, Clone, PartialEq)]
pub struct OutstandingRequest {
    /// The feedback-request id.
    pub request_id: String,
    /// The question text.
    pub question: String,
    /// Milliseconds elapsed since the request was created.
    pub elapsed_ms: u64,
    /// The system-computed effective autonomy bias for this request in
    /// `0.0..=1.0` (M2 computes the curve; M0 accepts it as an input).
    pub bias: f64,
    /// Whether a research-backed recommendation already exists for this request
    /// (the minimal per-request state; M3 produces the recommendation).
    pub has_recommendation: bool,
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
    /// The effective autonomy bias for this wake (`{{AUTONOMY_BIAS}}`), a
    /// system input in `0.0..=1.0`. M2 computes it; M0 takes a fixed/neutral
    /// value.
    pub autonomy_bias: f64,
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
}

impl DecisionContext {
    /// A neutral-bias context (bias 0.5) with the given spec root. Convenience
    /// for M0 where the bias computation (M2) is not yet wired.
    pub fn neutral(spec_root: impl Into<String>) -> Self {
        Self {
            autonomy_bias: 0.5,
            spec_root: Some(spec_root.into()),
            ..Default::default()
        }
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
            elapsed_ms: 1000,
            bias: 0.5,
            has_recommendation: false,
        });
        let r = ctx.render_outstanding();
        assert!(r.contains("id=fr-1"));
        assert!(r.contains("bias=0.50"));
    }
}
