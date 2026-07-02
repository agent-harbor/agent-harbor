// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Crate-integration coverage for research-backed recommendations
//! (Manager-Decision-Making **M3**).
//!
//! These are the higher-layer tests named in
//! `specs/Public/Manager-Decision-Making.milestones.org` §M3 Verification. Per
//! the initiative's TEST-DETERMINISM note they mock BOTH the LLM boundary
//! (`ScriptedManagerLlm`) AND the web-research surface (`ScriptedWebResearch`,
//! behind the `WebResearch` seam) — never live web / providers. A recording
//! mock counts research invocations so the tests can assert the
//! `has_recommendation` flag prevents a second research call.
//!
//! @tag manager
//! @tag manager-decision
//! @spec specs/Public/Manager-Decision-Making.milestones.org

use std::time::Duration;

use ah_lib_loader::AhLib;
use ah_manager_agent::decision::{
    AutonomyCurve, ConsentBoundary, DecisionContext, DecisionFramework, DecisionPoint,
    ManagerActionKind, ManagerSituation, OutstandingRequest, PromptAssembler, Recommendation,
    RecommendationEngine, RecommendationOutcome, RecommendationTiming, ResearchQuery,
    ScriptedManagerLlm, ScriptedWebResearch, WebResearch, WebResearchError,
};
use async_trait::async_trait;

/// A recording web-research double that counts calls AND records the queries it
/// was asked, so a test can assert both *how many* research runs happened and
/// *what* they researched (proving the act-path researches the same question).
#[derive(Default)]
struct RecordingResearch {
    calls: std::sync::Mutex<Vec<ResearchQuery>>,
}

#[async_trait]
impl WebResearch for RecordingResearch {
    async fn research(&self, query: &ResearchQuery) -> Result<Recommendation, WebResearchError> {
        self.calls.lock().unwrap().push(query.clone());
        Ok(Recommendation {
            request_id: query.request_id.clone(),
            answer: format!("researched: {}", query.question),
            rationale: "web evidence".into(),
            confidence: 0.75,
        })
    }
}

impl RecordingResearch {
    fn calls(&self) -> Vec<ResearchQuery> {
        self.calls.lock().unwrap().clone()
    }
}

fn request(request_id: &str, elapsed_ms: u64, has_recommendation: bool) -> OutstandingRequest {
    let curve = AutonomyCurve::flat(0.5);
    let mut r = OutstandingRequest::opened(request_id, "Which database?", 0, elapsed_ms, &curve);
    r.has_recommendation = has_recommendation;
    r
}

/// M3 verification: recommendations are produced immediately / on UI gesture /
/// after elapsed time per configuration.
///
/// Drives the configurable timing (deliverable 1) deterministically — elapsed
/// time is an input, never a wall clock — through the mocked web-research seam,
/// and confirms the `has_recommendation` dedup prevents redoing the research
/// (deliverable 3) on a later wake.
#[tokio::test]
async fn test_recommendation_timing_modes() {
    // --- Immediate: due the moment the question is opened (elapsed 0). ---
    {
        let engine = RecommendationEngine::new(
            ScriptedWebResearch::new("Use SQLite", "small footprint", 0.8),
            RecommendationTiming::Immediate,
        );
        let out = engine
            .maybe_recommend(
                &request("fr-imm", 0, false),
                Some("/repo/specs".into()),
                false,
            )
            .await
            .expect("recommend");
        let rec = out.produced().expect("immediate produces a recommendation");
        assert_eq!(rec.answer, "Use SQLite");
        assert_eq!(engine.research_surface().calls(), 1);
    }

    // --- OnUiGesture: NOT due on time alone; due only when the gesture fires. ---
    {
        let engine = RecommendationEngine::new(
            ScriptedWebResearch::new("Use Postgres", "scales", 0.7),
            RecommendationTiming::OnUiGesture,
        );
        // Lots of elapsed time, but no gesture → not due, no research.
        let not_due = engine
            .maybe_recommend(&request("fr-ui", 10 * 60 * 60 * 1000, false), None, false)
            .await
            .expect("recommend");
        assert_eq!(not_due, RecommendationOutcome::NotDue);
        assert_eq!(engine.research_surface().calls(), 0);

        // The user presses "get a recommendation" → due now.
        let due = engine
            .maybe_recommend(&request("fr-ui", 0, false), None, true)
            .await
            .expect("recommend");
        assert!(matches!(due, RecommendationOutcome::Produced(_)));
        assert_eq!(engine.research_surface().calls(), 1);
    }

    // --- AfterElapsed: due only once the configured elapsed threshold is met. ---
    {
        let engine = RecommendationEngine::new(
            ScriptedWebResearch::new("Adopt option B", "current best practice", 0.9),
            RecommendationTiming::after_elapsed(Duration::from_secs(2 * 60 * 60)),
        );
        // 1h elapsed < 2h threshold → not due.
        let early = engine
            .maybe_recommend(&request("fr-el", 60 * 60 * 1000, false), None, false)
            .await
            .expect("recommend");
        assert_eq!(early, RecommendationOutcome::NotDue);
        assert_eq!(engine.research_surface().calls(), 0);

        // A later heartbeat: 2h elapsed ≥ threshold → due, one research call.
        let due = engine
            .maybe_recommend(&request("fr-el", 2 * 60 * 60 * 1000, false), None, false)
            .await
            .expect("recommend");
        assert!(matches!(due, RecommendationOutcome::Produced(_)));
        assert_eq!(engine.research_surface().calls(), 1);

        // Deliverable 3: once a recommendation exists, a further wake does NOT
        // redo the research — the recording mock's count stays at 1.
        let deduped = engine
            .maybe_recommend(&request("fr-el", 5 * 60 * 60 * 1000, true), None, false)
            .await
            .expect("recommend");
        assert_eq!(deduped, RecommendationOutcome::AlreadyExists);
        assert_eq!(
            engine.research_surface().calls(),
            1,
            "has_recommendation must prevent a second research call"
        );
    }
}

/// M3 verification: when acting, the Manager follows an existing recommendation;
/// if none exists it performs the same web research before deciding.
///
/// Wires the full decide pipeline (scripted LLM) together with the recommendation
/// engine (scripted web research), covering deliverables 2 and 3:
/// - No recommendation yet → the act path researches the SAME question, then the
///   Manager decides with that recommendation.
/// - A recommendation already exists → the Manager follows it and NO second
///   research runs (asserted via the recording mock's call count).
#[tokio::test]
async fn test_act_follows_prior_recommendation_else_researches() {
    let research = RecordingResearch::default();
    // OnUiGesture timing so nothing is produced on the scheduled path — the act
    // path is the only trigger here, proving act-time research is independent of
    // the scheduled timing.
    let engine = RecommendationEngine::new(research, RecommendationTiming::OnUiGesture);

    // A permissive Manager that will make a product decision when it acts.
    let llm = ScriptedManagerLlm::new().with(
        ManagerSituation::AnswerImplementerQuestion,
        r#"{"action":"make_product_decision","decision":"Adopt option B per research."}"#,
    );
    let framework = DecisionFramework::new(PromptAssembler::new(AhLib::embedded()), llm);

    // === Case A: acting with NO prior recommendation → research now. ===
    {
        let req = request("fr-act", 0, false);
        // The Manager decides to act on the parked question.
        let dp = DecisionPoint::parked(&req.request_id, &req.question, vec![]);
        let mut ctx = DecisionContext::with_curve("/repo/specs", AutonomyCurve::flat(0.9));
        ctx.outstanding_requests.push(req.clone());

        // Before deciding, the act path finds no recommendation and researches.
        let outcome = engine
            .recommendation_for_action(&req, ctx.spec_root.clone())
            .await
            .expect("act-path research");
        let rec = outcome.produced().expect("research produced a recommendation");
        // It researched the SAME question the recommendation prompt would have.
        assert_eq!(rec.answer, "researched: Which database?");
        assert_eq!(engine.research_surface().calls().len(), 1);
        assert_eq!(
            engine.research_surface().calls()[0].question,
            "Which database?"
        );

        // The Manager then decides (following the just-produced recommendation).
        let decision = framework
            .decide(&dp, &ctx, &ConsentBoundary::permissive())
            .await
            .expect("decide");
        assert_eq!(
            decision.chosen.kind(),
            ManagerActionKind::MakeProductDecision
        );
        assert!(decision.may_act());
    }

    // === Case B: acting WITH a prior recommendation → follow it, no research. ===
    {
        // Same request, now flagged as having a recommendation (the system set
        // the M2 flag after Case A produced one).
        let req = request("fr-act", 0, true);
        let outcome = engine
            .recommendation_for_action(&req, Some("/repo/specs".into()))
            .await
            .expect("act-path follow");
        assert_eq!(outcome, RecommendationOutcome::AlreadyExists);
        // Deliverable 3: NO second research call — the count is unchanged.
        assert_eq!(
            engine.research_surface().calls().len(),
            1,
            "an existing recommendation must be followed, not re-researched"
        );
    }
}
