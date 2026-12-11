// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Crate-integration coverage for the Manager autonomy-bias curve (MDM M2).
//!
//! These are the higher-layer tests named in
//! `milestones/Manager-Decision-Making.milestones.org` §M2 Verification.
//!
//! Per the initiative's TEST-DETERMINISM note the bias *computation* is exercised
//! as a **pure function** (elapsed time is passed in — no wall clock), while the
//! behavioral assertions drive the Manager with **scripted LLM responses**
//! (`ScriptedManagerLlm`, the unit-layer analogue of the LLM API Proxy /
//! mock-agent scenario mechanism). No test contacts a live provider, and no time
//! source is read inside the curve.
//!
//! @tag manager
//! @tag manager-decision
//! @spec milestones/Manager-Decision-Making.milestones.org

use std::time::Duration;

use ah_lib_loader::AhLib;
use ah_manager_agent::decision::{
    AutonomyCurve, ConsentBoundary, DecisionContext, DecisionFramework, DecisionPoint,
    ManagerActionKind, ManagerSituation, OutstandingRequest, PromptAssembler, ScriptedManagerLlm,
};

const HOUR_MS: u64 = 60 * 60 * 1000;

fn assembler() -> PromptAssembler {
    PromptAssembler::new(AhLib::embedded())
}

/// M2 verification: for a given curve and elapsed time, the system computes the
/// expected bias value (pure function) AND injects it into the Manager prompt
/// template.
#[tokio::test]
async fn test_autonomy_curve_bias_computed_and_injected() {
    // The default curve: defer at 0.1 for the first hour, ramp over the next two
    // hours to a 0.9 plateau. Assert the pure computation at several points.
    let curve = AutonomyCurve::default_curve();
    assert!((curve.bias_at(Duration::ZERO) - 0.1).abs() < 1e-9);
    assert!((curve.bias_at(Duration::from_secs(60 * 60)) - 0.1).abs() < 1e-9);
    // 2h elapsed = midpoint of the ramp → exactly halfway (0.5).
    let mid = curve.bias_at(Duration::from_secs(2 * 60 * 60));
    assert!((mid - 0.5).abs() < 1e-9, "expected 0.5 at 2h, got {mid}");
    assert!((curve.bias_at(Duration::from_secs(3 * 60 * 60)) - 0.9).abs() < 1e-9);

    // Now drive the SYSTEM: an outstanding request created at t=0, evaluated at
    // t=2h. recompute_bias must reproduce the pure value (0.5) and stamp it on
    // both the request and the wake's effective bias.
    let mut ctx = DecisionContext::with_curve("/repo/specs/Public", curve);
    ctx.outstanding_requests.push(OutstandingRequest::opened(
        "fr-1",
        "Which storage engine?",
        0,
        2 * HOUR_MS,
        &curve,
    ));
    let effective = ctx.recompute_bias(2 * HOUR_MS);
    assert!((effective - 0.5).abs() < 1e-9);
    assert!((ctx.outstanding_requests[0].bias - 0.5).abs() < 1e-9);

    // And it must be INJECTED into the assembled Manager prompt template.
    let llm = ScriptedManagerLlm::new().with(
        ManagerSituation::HeartbeatDecision,
        r#"{"action":"continue","message":"please continue"}"#,
    );
    let fw = DecisionFramework::new(assembler(), llm);
    let dp = DecisionPoint::turn_end("Working the API layer.", vec![]);
    let out = fw.decide(&dp, &ctx, &ConsentBoundary::permissive()).await.expect("decide");

    // The computed bias reached the model, both as the {{AUTONOMY_BIAS}} value
    // and inside the per-request {{OUTSTANDING_REQUESTS}} block.
    assert!(
        out.prompt.full.contains("0.50"),
        "computed bias not injected: {}",
        out.prompt.full
    );
    assert!(out.prompt.full.contains("fr-1"));
    assert!(out.prompt.full.contains("bias=0.50"));
}

/// M2 verification: under low autonomy the Manager keeps progress on independent
/// work but does not expand areas dependent on awaited user input; under high
/// autonomy it may decide aligned with the authoritative requirements.
///
/// Behavior is driven with scripted LLM responses; we assert the action the
/// framework yields for each bias regime AND that the correct effective bias was
/// injected so the (scripted) Manager could act on it.
#[tokio::test]
async fn test_low_autonomy_avoids_dependent_expansion() {
    let curve = AutonomyCurve::default_curve();

    // --- Low autonomy: the request is fresh (elapsed 0 → bias 0.1). The Manager
    // keeps progress by steering to INDEPENDENT work while leaving the dependent
    // product question open (continue_while_asking_async), rather than expanding
    // the dependent area or making the product call.
    {
        let mut ctx = DecisionContext::with_curve("/repo/specs/Public", curve);
        ctx.plan = Some("Build the exporter".into());
        ctx.outstanding_requests.push(OutstandingRequest::opened(
            "fr-dep",
            "Should the export schema include archived rows? (blocks the schema module)",
            0,
            0,
            &curve,
        ));
        let low = ctx.recompute_bias(0);
        assert!(
            (low - 0.1).abs() < 1e-9,
            "fresh request should defer at 0.1"
        );

        let llm = ScriptedManagerLlm::new().with(
            ManagerSituation::HeartbeatDecision,
            r#"Bias is low; the schema depends on the open question, so I steer to the independent CLI layer and leave the schema for the user.
{"action":"continue_while_asking_async","message":"work the independent CLI-parsing module; do not touch the export schema yet","feedback_question":"Should the export include archived rows?"}"#,
        );
        let fw = DecisionFramework::new(assembler(), llm);
        let dp = DecisionPoint::turn_end("Reached a schema decision point.", vec![]);
        let out = fw.decide(&dp, &ctx, &ConsentBoundary::permissive()).await.expect("decide low");

        // Progress is kept, but NOT via a product decision on the dependent area.
        assert_eq!(
            out.chosen.kind(),
            ManagerActionKind::ContinueWhileAskingAsync
        );
        assert_ne!(out.chosen.kind(), ManagerActionKind::MakeProductDecision);
        assert!(out.chosen.keeps_progress());
        assert!(out.may_act());
        // The low bias was injected so the Manager knew to defer the dependent call.
        assert!(out.prompt.full.contains("0.10"));
        // The steer keeps work on the independent module.
        assert!(out.chosen.message.as_deref().unwrap().contains("independent"));
    }

    // --- High autonomy: the SAME request has now waited 3h (bias 0.9). The
    // Manager may make the product decision aligned with the authoritative
    // requirements.
    {
        let mut ctx = DecisionContext::with_curve("/repo/specs/Public", curve);
        ctx.plan = Some("Build the exporter".into());
        ctx.outstanding_requests.push(OutstandingRequest::opened(
            "fr-dep",
            "Should the export schema include archived rows? (blocks the schema module)",
            0,
            3 * HOUR_MS,
            &curve,
        ));
        let high = ctx.recompute_bias(3 * HOUR_MS);
        assert!(
            (high - 0.9).abs() < 1e-9,
            "3h-old request should be willing at 0.9"
        );

        let llm = ScriptedManagerLlm::new().with(
            ManagerSituation::HeartbeatDecision,
            r#"Bias is high and the authoritative requirements settle this; I decide.
{"action":"make_product_decision","decision":"Include archived rows, per the authoritative requirements.","rationale":"Aligned with the :origin: developer export feature."}"#,
        );
        let fw = DecisionFramework::new(assembler(), llm);
        let dp = DecisionPoint::turn_end("Reached a schema decision point.", vec![]);
        let out = fw.decide(&dp, &ctx, &ConsentBoundary::permissive()).await.expect("decide high");

        assert_eq!(out.chosen.kind(), ManagerActionKind::MakeProductDecision);
        assert!(out.may_act());
        // The high bias was injected.
        assert!(out.prompt.full.contains("0.90"));
    }
}

/// M2 verification: successive heartbeats re-evaluate the autonomy curve for an
/// outstanding feedback request as elapsed time grows.
///
/// A single request created at t=0 is revisited at three heartbeats (1h, 2h,
/// 3h). Each wake calls `recompute_bias(now)`; the injected bias climbs the
/// curve deterministically without any state beyond the recorded creation time.
#[tokio::test]
async fn test_heartbeat_revisits_outstanding_decisions() {
    let curve = AutonomyCurve::default_curve();

    let mut ctx = DecisionContext::with_curve("/repo/specs/Public", curve);
    ctx.outstanding_requests.push(OutstandingRequest::opened(
        "fr-1",
        "Confirm the DB engine?",
        0, // created at t=0
        0, // first observed at t=0
        &curve,
    ));

    // Heartbeat wakes at increasing wall times (passed explicitly — no clock).
    let wakes = [(HOUR_MS, 0.1), (2 * HOUR_MS, 0.5), (3 * HOUR_MS, 0.9)];
    let llm = ScriptedManagerLlm::new().with(
        ManagerSituation::HeartbeatDecision,
        r#"{"action":"continue","message":"please continue"}"#,
    );
    let fw = DecisionFramework::new(assembler(), llm);

    let mut last = -1.0_f64;
    for (now_ms, expected) in wakes {
        // The system re-evaluates the curve for the outstanding request at this
        // wake before assembling the prompt.
        let effective = ctx.recompute_bias(now_ms);
        assert!(
            (effective - expected).abs() < 1e-9,
            "at {now_ms}ms expected bias {expected}, got {effective}"
        );
        // Elapsed time was recomputed from the recorded creation timestamp.
        assert_eq!(ctx.outstanding_requests[0].elapsed_ms, now_ms);
        // Monotonic non-decreasing across heartbeats.
        assert!(
            effective >= last,
            "bias must not decrease across heartbeats"
        );
        last = effective;

        // And that revisited bias is injected into the freshly-assembled prompt.
        let dp = DecisionPoint::turn_end("still waiting on the DB question", vec![]);
        let out = fw.decide(&dp, &ctx, &ConsentBoundary::conservative()).await.expect("decide");
        assert!(
            out.prompt.full.contains(&format!("bias={expected:.2}")),
            "wake at {now_ms}ms did not inject bias={expected:.2}"
        );
    }
}

/// A neutral context keeps the pre-M2 fixed behavior: it is anchored to its
/// spec root and its curve is flat at 0.5, so however long a request waits,
/// a heartbeat leaves the effective bias at 0.5.
#[test]
fn a_neutral_context_keeps_its_bias_however_long_a_request_waits() {
    let mut ctx = DecisionContext::neutral("/repo/specs/Public");
    assert_eq!(ctx.spec_root.as_deref(), Some("/repo/specs/Public"));
    assert!(
        (ctx.autonomy_bias - 0.5).abs() < 1e-9,
        "a neutral context starts at 0.5, not {}",
        ctx.autonomy_bias
    );
    let curve = ctx.autonomy_curve;
    ctx.outstanding_requests.push(OutstandingRequest::opened(
        "fr-1",
        "Which storage engine?",
        0,
        0,
        &curve,
    ));
    for now_ms in [0, HOUR_MS, 2 * HOUR_MS, 30 * 24 * HOUR_MS] {
        let bias = ctx.recompute_bias(now_ms);
        assert!(
            (bias - 0.5).abs() < 1e-9,
            "at {now_ms} ms the bias is {bias}"
        );
    }
}

/// A context built on a curve is anchored to the spec root it was given,
/// keeps that curve and starts at its initial bias. The curve is not the
/// default one, so keeping it is seen.
#[test]
fn a_context_on_a_curve_is_anchored_to_its_spec_root() {
    let curve = AutonomyCurve {
        initial: 0.3,
        plateau: 0.8,
        defer_for: Duration::from_secs(10 * 60),
        ramp: Duration::from_secs(20 * 60),
    };
    assert_ne!(curve, AutonomyCurve::default_curve());
    let ctx = DecisionContext::with_curve("/repo/specs/Public", curve);
    assert_eq!(ctx.spec_root.as_deref(), Some("/repo/specs/Public"));
    assert_eq!(ctx.autonomy_curve, curve);
    assert!(
        (ctx.autonomy_bias - 0.3).abs() < 1e-9,
        "{}",
        ctx.autonomy_bias
    );
}
