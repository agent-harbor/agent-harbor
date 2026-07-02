// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Research-backed recommendations (Manager-Decision-Making **M3**).
//!
//! Per `specs/Public/Manager-Agent.md` §"Research-backed recommendations" and
//! `specs/Public/Manager-Agent-Invocations.md` §"Feedback recommendation", the
//! Manager can produce a **recommended answer** for an outstanding
//! user-feedback question, backed by **heavy web research**, on a configurable
//! schedule; and when it later decides to *act* on that question it follows its
//! own prior recommendation rather than re-researching.
//!
//! This module implements the three M3 deliverables:
//!
//! 1. A heavy-web-research recommendation for a user-feedback question, with
//!    configurable timing ([`RecommendationTiming`]): immediately for every
//!    question, on a UI-gesture trigger, or after a configured elapsed time.
//!    Timing is modelled as a **pure/deterministic** decision that takes the
//!    elapsed time as input (mirroring [`AutonomyCurve`](crate::decision::AutonomyCurve)),
//!    never a wall clock.
//! 2. When acting, the Manager follows an existing recommendation; if it acts
//!    without one, it conducts the **same** heavy web research at that point,
//!    before deciding ([`RecommendationEngine::recommendation_for_action`]).
//! 3. The recommendation-provided flag
//!    ([`OutstandingRequest::has_recommendation`](crate::decision::OutstandingRequest),
//!    the MDM M2 per-request state) prevents redoing the research — the engine
//!    short-circuits both the scheduled path and the act path when a
//!    recommendation already exists.
//!
//! # The web-research seam
//!
//! "Heavy web research" is not performed by this crate: it is a capability the
//! Manager *invokes*. We model it behind the [`WebResearch`] trait so tests can
//! mock it (per the initiative's TEST-DETERMINISM note: never live web /
//! providers). Production wires a real deep-research surface (the `ah research`
//! path / a `WebSearch`+`WebFetch` skill) behind [`WebResearch`]; tests supply
//! [`ScriptedWebResearch`], a recording double that returns a fixed
//! recommendation and counts how many times it was invoked — so a test can
//! assert the `has_recommendation` flag prevents a second research call.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::decision::context::OutstandingRequest;

/// The inputs a web-research recommendation is conducted against — assembled by
/// the system from the outstanding feedback request and its surrounding
/// context, exactly the variables the `Feedback-Recommendation.md` template
/// injects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResearchQuery {
    /// The feedback-request id the recommendation is attached to.
    pub request_id: String,
    /// The question (and its options) to research.
    pub question: String,
    /// The project spec-root location — where the Manager reads the
    /// authoritative requirements to keep the recommendation aligned. Only the
    /// location is passed, never the goals as content (per MDM M0/M2).
    pub spec_root: Option<String>,
}

impl ResearchQuery {
    /// Build a research query for an outstanding request against `spec_root`.
    pub fn for_request(request: &OutstandingRequest, spec_root: Option<String>) -> Self {
        Self {
            request_id: request.request_id.clone(),
            question: request.question.clone(),
            spec_root,
        }
    }
}

/// A recommendation the heavy web research produced for a feedback question.
///
/// This is the durable per-request artifact the `Feedback-Recommendation.md`
/// prompt records: the recommended answer, a short rationale citing what was
/// found, and a confidence. When the Manager later acts on the question it
/// delivers [`Recommendation::answer`] rather than re-researching.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Recommendation {
    /// The feedback-request id this recommendation is attached to.
    pub request_id: String,
    /// The recommended answer / option for the question.
    pub answer: String,
    /// A short rationale citing what the research found.
    pub rationale: String,
    /// The Manager's confidence in the recommendation, in `0.0..=1.0`.
    pub confidence: f64,
}

/// Errors from the web-research seam.
#[derive(Debug, thiserror::Error)]
pub enum WebResearchError {
    /// The scripted double had no recommendation scripted for the request.
    #[error("no scripted recommendation for request {0:?}")]
    NoScriptedRecommendation(String),
    /// A production research surface failure.
    #[error("web research failed: {0}")]
    Provider(String),
}

/// The **seam** the Manager invokes to conduct heavy web research for a
/// feedback question and produce a [`Recommendation`].
///
/// This is the M3 analogue of the [`ManagerLlm`](crate::decision::ManagerLlm)
/// boundary: the one non-deterministic surface (the web + a research agent) is
/// modelled as a trait so it is mockable. Production wires a real deep-research
/// capability behind it; tests drive [`ScriptedWebResearch`], never live web.
#[async_trait]
pub trait WebResearch: Send + Sync {
    /// Conduct heavy web research for `query` and return a recommendation.
    async fn research(&self, query: &ResearchQuery) -> Result<Recommendation, WebResearchError>;
}

/// A deterministic [`WebResearch`] test double that replays a fixed
/// recommendation and **counts** how many times research was actually
/// conducted.
///
/// The call count is the crux of the M3 dedup verification: a test asserts that
/// once a recommendation exists (`has_recommendation == true`) the engine never
/// invokes research again — so `calls()` stays at the value it had after the
/// first (and only) research.
#[derive(Default)]
pub struct ScriptedWebResearch {
    answer: String,
    rationale: String,
    confidence: f64,
    calls: AtomicUsize,
}

impl ScriptedWebResearch {
    /// A double that returns `answer` (with `rationale` / `confidence`) for
    /// every request.
    pub fn new(answer: impl Into<String>, rationale: impl Into<String>, confidence: f64) -> Self {
        Self {
            answer: answer.into(),
            rationale: rationale.into(),
            confidence,
            calls: AtomicUsize::new(0),
        }
    }

    /// How many times [`WebResearch::research`] has been invoked. A recording
    /// mock so tests can assert the dedup prevents a second research call.
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl WebResearch for ScriptedWebResearch {
    async fn research(&self, query: &ResearchQuery) -> Result<Recommendation, WebResearchError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(Recommendation {
            request_id: query.request_id.clone(),
            answer: self.answer.clone(),
            rationale: self.rationale.clone(),
            confidence: self.confidence,
        })
    }
}

/// When the Manager produces a research-backed recommendation for an
/// outstanding feedback question (M3 deliverable 1).
///
/// Modelled as a small pure/deterministic policy: [`RecommendationTiming::is_due`]
/// takes the elapsed time and whether a UI gesture fired as **inputs** — it
/// never reads a wall clock — so callers (the loop driver / a heartbeat) drive
/// it with the same measured elapsed time MDM M2's [`AutonomyCurve`] uses.
///
/// [`AutonomyCurve`]: crate::decision::AutonomyCurve
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "mode")]
pub enum RecommendationTiming {
    /// Produce a recommendation **immediately** for every question, the moment
    /// it is opened (elapsed time and gestures are irrelevant).
    Immediate,
    /// Produce a recommendation only when a **UI gesture** explicitly requests
    /// one (a user pressed "get a recommendation"); time alone never triggers.
    OnUiGesture,
    /// Produce a recommendation **after** the request has been outstanding for
    /// at least `after`.
    AfterElapsed {
        /// The elapsed-time threshold the request must reach before a
        /// recommendation is due.
        #[serde(with = "duration_secs")]
        after: Duration,
    },
}

impl RecommendationTiming {
    /// After the request has been outstanding for `after`, a recommendation
    /// becomes due. Convenience constructor.
    pub fn after_elapsed(after: Duration) -> Self {
        RecommendationTiming::AfterElapsed { after }
    }

    /// Whether a recommendation is **due** for a request that has been
    /// outstanding for `elapsed`, given whether a UI gesture requested one this
    /// wake.
    ///
    /// Pure: depends only on `self`, `elapsed`, and `ui_gesture`. This is the
    /// deterministic timing model (M3 deliverable 1) — the caller measures
    /// `elapsed` once (from the request's recorded `created_at`, exactly as the
    /// autonomy curve does) and passes it in.
    ///
    /// - [`Immediate`](Self::Immediate): always due (even at `elapsed == 0`).
    /// - [`OnUiGesture`](Self::OnUiGesture): due iff `ui_gesture`.
    /// - [`AfterElapsed`](Self::AfterElapsed): due iff `elapsed >= after`. A UI
    ///   gesture also forces it (a user asking always wins).
    pub fn is_due(&self, elapsed: Duration, ui_gesture: bool) -> bool {
        match *self {
            RecommendationTiming::Immediate => true,
            RecommendationTiming::OnUiGesture => ui_gesture,
            RecommendationTiming::AfterElapsed { after } => ui_gesture || elapsed >= after,
        }
    }

    /// [`is_due`](Self::is_due) driven by milliseconds of elapsed time (the wire
    /// form the per-request state carries via
    /// [`OutstandingRequest::elapsed_ms`](crate::decision::OutstandingRequest)).
    pub fn is_due_ms(&self, elapsed_ms: u64, ui_gesture: bool) -> bool {
        self.is_due(Duration::from_millis(elapsed_ms), ui_gesture)
    }
}

/// Why the engine did or did not conduct research for a request.
#[derive(Debug, Clone, PartialEq)]
pub enum RecommendationOutcome {
    /// Research was conducted and produced a fresh recommendation.
    Produced(Recommendation),
    /// A recommendation already existed (the `has_recommendation` flag was set),
    /// so research was **not** redone (M3 deliverable 3). The engine surfaces
    /// the existing flag; the recommendation content itself lives with the
    /// request store the system owns.
    AlreadyExists,
    /// A recommendation was not due yet under the configured timing (only for
    /// the scheduled path).
    NotDue,
}

impl RecommendationOutcome {
    /// The recommendation this outcome produced, if any.
    pub fn produced(&self) -> Option<&Recommendation> {
        match self {
            RecommendationOutcome::Produced(r) => Some(r),
            _ => None,
        }
    }
}

/// Drives research-backed recommendations over the [`WebResearch`] seam,
/// honouring the configured [`RecommendationTiming`] and the per-request
/// `has_recommendation` dedup flag.
///
/// The engine is deliberately thin and deterministic: it decides *whether* to
/// research (timing + dedup) and, when it does, invokes the seam once. It never
/// reads a clock — elapsed time and gestures come in as inputs.
pub struct RecommendationEngine<R: WebResearch> {
    research: R,
    timing: RecommendationTiming,
}

impl<R: WebResearch> RecommendationEngine<R> {
    /// Build an engine over the research seam with the configured timing.
    pub fn new(research: R, timing: RecommendationTiming) -> Self {
        Self { research, timing }
    }

    /// The configured timing.
    pub fn timing(&self) -> RecommendationTiming {
        self.timing
    }

    /// Access the underlying research seam (e.g. to read a recording double's
    /// call count in a test).
    pub fn research_surface(&self) -> &R {
        &self.research
    }

    /// The **scheduled** recommendation path (M3 deliverable 1): at a wake, if a
    /// recommendation for `request` is due under the timing (and one does not
    /// already exist), conduct the research and return the fresh
    /// recommendation.
    ///
    /// Returns:
    /// - [`RecommendationOutcome::AlreadyExists`] if `request.has_recommendation`
    ///   — the dedup short-circuit; research is not invoked (deliverable 3).
    /// - [`RecommendationOutcome::NotDue`] if the timing has not fired for the
    ///   request's `elapsed_ms` / this wake's `ui_gesture`.
    /// - [`RecommendationOutcome::Produced`] otherwise, after one research call.
    ///
    /// The caller (the system) is responsible for setting
    /// `request.has_recommendation = true` once a recommendation is produced, so
    /// the next wake short-circuits.
    pub async fn maybe_recommend(
        &self,
        request: &OutstandingRequest,
        spec_root: Option<String>,
        ui_gesture: bool,
    ) -> Result<RecommendationOutcome, WebResearchError> {
        if request.has_recommendation {
            return Ok(RecommendationOutcome::AlreadyExists);
        }
        if !self.timing.is_due_ms(request.elapsed_ms, ui_gesture) {
            return Ok(RecommendationOutcome::NotDue);
        }
        let query = ResearchQuery::for_request(request, spec_root);
        let recommendation = self.research.research(&query).await?;
        Ok(RecommendationOutcome::Produced(recommendation))
    }

    /// The **act** path (M3 deliverable 2): the Manager has decided to act on
    /// `request`. If a recommendation already exists it follows its own
    /// recommendation — research is **not** redone (deliverable 3), signalled by
    /// [`RecommendationOutcome::AlreadyExists`]. If none exists it conducts the
    /// **same** heavy web research now, before deciding, returning the fresh
    /// [`RecommendationOutcome::Produced`] the Manager then acts on.
    ///
    /// Unlike [`maybe_recommend`](Self::maybe_recommend), the act path ignores
    /// timing: acting is the trigger. It never returns
    /// [`RecommendationOutcome::NotDue`].
    pub async fn recommendation_for_action(
        &self,
        request: &OutstandingRequest,
        spec_root: Option<String>,
    ) -> Result<RecommendationOutcome, WebResearchError> {
        if request.has_recommendation {
            return Ok(RecommendationOutcome::AlreadyExists);
        }
        let query = ResearchQuery::for_request(request, spec_root);
        let recommendation = self.research.research(&query).await?;
        Ok(RecommendationOutcome::Produced(recommendation))
    }
}

/// `serde` helper: represent a [`Duration`] as whole seconds so a
/// [`RecommendationTiming::AfterElapsed`] round-trips through config cleanly.
mod duration_secs {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u64(d.as_secs())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
        let secs = u64::deserialize(d)?;
        Ok(Duration::from_secs(secs))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decision::autonomy::AutonomyCurve;

    fn request(elapsed_ms: u64, has_recommendation: bool) -> OutstandingRequest {
        let curve = AutonomyCurve::flat(0.5);
        let mut r = OutstandingRequest::opened("fr-1", "Which DB?", 0, elapsed_ms, &curve);
        r.has_recommendation = has_recommendation;
        r
    }

    #[test]
    fn immediate_is_always_due() {
        let t = RecommendationTiming::Immediate;
        assert!(t.is_due(Duration::ZERO, false));
        assert!(t.is_due(Duration::from_secs(9_999), false));
    }

    #[test]
    fn on_ui_gesture_only_on_gesture() {
        let t = RecommendationTiming::OnUiGesture;
        assert!(!t.is_due(Duration::from_secs(9_999), false));
        assert!(t.is_due(Duration::ZERO, true));
    }

    #[test]
    fn after_elapsed_thresholds_and_gesture_forces() {
        let t = RecommendationTiming::after_elapsed(Duration::from_secs(60));
        assert!(!t.is_due(Duration::from_secs(59), false));
        assert!(t.is_due(Duration::from_secs(60), false));
        // A UI gesture forces it even before the threshold.
        assert!(t.is_due(Duration::from_secs(1), true));
    }

    #[test]
    fn timing_config_round_trips_through_json() {
        let t = RecommendationTiming::after_elapsed(Duration::from_secs(3600));
        let json = serde_json::to_string(&t).unwrap();
        let back: RecommendationTiming = serde_json::from_str(&json).unwrap();
        assert_eq!(t, back);
    }

    #[tokio::test]
    async fn maybe_recommend_dedups_on_existing_recommendation() {
        let engine = RecommendationEngine::new(
            ScriptedWebResearch::new("Use SQLite", "small", 0.8),
            RecommendationTiming::Immediate,
        );
        // A request that already has a recommendation is not re-researched.
        let out = engine.maybe_recommend(&request(0, true), None, false).await.unwrap();
        assert_eq!(out, RecommendationOutcome::AlreadyExists);
        assert_eq!(engine.research_surface().calls(), 0);
    }

    #[tokio::test]
    async fn maybe_recommend_not_due_does_not_research() {
        let engine = RecommendationEngine::new(
            ScriptedWebResearch::new("x", "y", 0.5),
            RecommendationTiming::after_elapsed(Duration::from_secs(60)),
        );
        let out = engine.maybe_recommend(&request(30_000, false), None, false).await.unwrap();
        assert_eq!(out, RecommendationOutcome::NotDue);
        assert_eq!(engine.research_surface().calls(), 0);
    }

    #[tokio::test]
    async fn act_researches_when_none_then_follows_when_present() {
        let engine = RecommendationEngine::new(
            ScriptedWebResearch::new("Adopt B", "evidence", 0.9),
            RecommendationTiming::OnUiGesture,
        );
        // No recommendation yet → research now, before deciding.
        let produced = engine
            .recommendation_for_action(&request(0, false), Some("/repo/specs".into()))
            .await
            .unwrap();
        assert!(matches!(produced, RecommendationOutcome::Produced(_)));
        assert_eq!(produced.produced().unwrap().answer, "Adopt B");
        assert_eq!(engine.research_surface().calls(), 1);

        // Now one exists → follow it, no second research call.
        let followed = engine
            .recommendation_for_action(&request(0, true), Some("/repo/specs".into()))
            .await
            .unwrap();
        assert_eq!(followed, RecommendationOutcome::AlreadyExists);
        assert_eq!(engine.research_surface().calls(), 1);
    }
}
