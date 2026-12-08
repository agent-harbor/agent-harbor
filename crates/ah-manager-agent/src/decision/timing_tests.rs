// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests of the evaluation schedule. Pure functions over explicit
//! times; nothing is mocked.

use std::time::Duration;

use super::*;
use crate::decision::AutonomyCurve;

const T: u64 = 1_800_000_000_000;
const SEC: u64 = 1000;
const MIN: u64 = 60 * SEC;

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// A warm, exact, qualifying cache expiring `in_ms` after `T`.
fn warm(in_ms: u64, lifetime: Duration) -> CacheDeadline {
    CacheDeadline {
        deadline_ms: T + in_ms,
        lifetime,
        confidence: DeadlineConfidence::Exact,
        warm: true,
        stake_qualifies: true,
    }
}

fn at(mode: AutoAnswerTiming, deadline: Option<&CacheDeadline>, p90: Duration) -> Evaluation {
    // The elapsed schedule: the default curve reaches 0.5 two hours in.
    let elapsed_after = AutonomyCurve::default_curve().time_to_reach(0.5).expect("reached");
    evaluation_at(mode, T, elapsed_after, deadline, p90)
}

/// For elapsed, cache-deadline and earliest, the evaluation times for a given
/// curve, deadline, lifetime and decision-time percentile; neutral, learned,
/// capacity and below-threshold surfaces produce the elapsed schedule under
/// every mode.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#deadline-anchored-timing
#[test]
fn test_evaluation_schedule_per_timing_mode() {
    use AutoAnswerTiming::{CacheDeadline as Deadline, Earliest, Elapsed};
    use EvaluationReason as Why;
    let elapsed = Evaluation {
        at_ms: T + 120 * MIN,
        reason: Why::Elapsed,
    };

    // A 1-hour cache expiring 50 minutes in, decisions taking 20 s at p90:
    // the margin is 10% of the hour (6 min) plus 20 s, so it fires 43:40 in.
    let hour = warm(50 * MIN, secs(3600));
    let fire = Evaluation {
        at_ms: T + 50 * MIN - 380 * SEC,
        reason: Why::CacheDeadline,
    };
    assert_eq!(at(Elapsed, Some(&hour), secs(20)), elapsed);
    assert_eq!(at(Deadline, Some(&hour), secs(20)), fire);
    assert_eq!(at(Earliest, Some(&hour), secs(20)), fire);

    // A 5-minute cache written as the item arrived, p90 30 s: the 60 s floor
    // applies (10% is 30 s), so it fires at 3:30 (the spec's worked example).
    let five = warm(5 * MIN, secs(300));
    assert_eq!(
        at(Deadline, Some(&five), secs(30)),
        Evaluation {
            at_ms: T + 210 * SEC,
            reason: Why::CacheDeadline
        }
    );

    // A deadline later than the elapsed schedule: cache-deadline waits for
    // it, earliest takes the elapsed evaluation.
    let late = warm(180 * MIN, secs(3600));
    assert_eq!(
        at(Deadline, Some(&late), secs(30)),
        Evaluation {
            at_ms: T + 180 * MIN - 390 * SEC,
            reason: Why::CacheDeadline
        }
    );
    assert_eq!(at(Earliest, Some(&late), secs(30)), elapsed);

    // A fire time already past when the item arrived: at once.
    let soon = warm(60 * SEC, secs(300));
    assert_eq!(
        at(Deadline, Some(&soon), secs(30)),
        Evaluation {
            at_ms: T,
            reason: Why::CacheDeadline
        }
    );

    // Surfaces the deadline does not apply to evaluate on the elapsed
    // schedule under every mode.
    let neutral = CacheDeadline {
        warm: false,
        ..hour
    };
    let learned = CacheDeadline {
        confidence: DeadlineConfidence::Learned,
        ..hour
    };
    let small = CacheDeadline {
        stake_qualifies: false,
        ..hour
    };
    let estimated = CacheDeadline {
        confidence: DeadlineConfidence::Estimated,
        ..hour
    };
    for mode in AutoAnswerTiming::ALL {
        for (what, deadline) in [
            ("neutral or expiring", Some(&neutral)),
            ("learned", Some(&learned)),
            ("below the threshold", Some(&small)),
            ("capacity (no deadline)", None),
        ] {
            assert_eq!(
                at(mode, deadline, secs(20)),
                elapsed,
                "{mode} on a {what} surface"
            );
        }
    }
    // An estimated deadline is used like an exact one.
    assert_eq!(at(Deadline, Some(&estimated), secs(20)), fire);
}

/// The fire margin: the larger of 60 s and 10% of the lifetime, plus the
/// decision time's 90th percentile.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#deadline-anchored-timing
#[test]
fn test_fire_margin_includes_the_decision_time() {
    assert_eq!(fire_margin(secs(300), Duration::ZERO), secs(60));
    assert_eq!(fire_margin(secs(300), secs(30)), secs(90));
    assert_eq!(fire_margin(secs(3600), secs(30)), secs(390));
    assert_eq!(fire_margin(secs(7200), secs(5)), secs(725));
}

/// The decision-time percentile and the curve's time to a bias.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#deadline-anchored-timing
#[test]
fn test_decision_times_p90_and_curve_time_to_reach() {
    let mut times = DecisionTimes::default();
    assert_eq!(times.p90(), Duration::ZERO, "nothing measured yet");
    for n in 1..=10 {
        times.record(secs(n));
    }
    // Nearest rank: the 9th of 10.
    assert_eq!(times.p90(), secs(9));
    // Only the latest window counts: 150 fast decisions displace the slow.
    for _ in 0..150 {
        times.record(secs(1));
    }
    assert_eq!(times.p90(), secs(1));

    let curve = AutonomyCurve::default_curve();
    assert_eq!(curve.time_to_reach(0.1), Some(Duration::ZERO));
    assert_eq!(curve.time_to_reach(0.5), Some(secs(2 * 3600)));
    assert_eq!(curve.time_to_reach(0.9), Some(secs(3 * 3600)));
    assert_eq!(curve.time_to_reach(0.95), None, "the plateau is 0.9");
    assert_eq!(
        AutonomyCurve::flat(0.5).time_to_reach(0.5),
        Some(Duration::ZERO)
    );
    assert_eq!(AutonomyCurve::flat(0.5).time_to_reach(0.6), None);
}

/// The mode's spellings round-trip; an unknown one is refused naming it.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#deadline-anchored-timing
#[test]
fn test_auto_answer_timing_spellings() {
    for mode in AutoAnswerTiming::ALL {
        assert_eq!(mode.as_str().parse::<AutoAnswerTiming>(), Ok(mode));
        let json = serde_json::to_string(&mode).expect("serialize");
        assert_eq!(json, format!("\"{}\"", mode.as_str()));
    }
    assert_eq!(AutoAnswerTiming::default(), AutoAnswerTiming::Elapsed);
    let error = "deadline".parse::<AutoAnswerTiming>().expect_err("unknown");
    assert!(error.to_string().contains("\"deadline\""), "{error}");
}

/// At a deadline evaluation, a permitted answer is delivered; a deferred
/// action is not; and nothing but a permitted answer reaches a session held
/// on a blocking question, because any message delivered there is taken as
/// its reply (a `continue` would approve the operation).
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#deadline-anchored-timing
#[test]
fn test_deadline_step_delivers_only_what_the_boundary_permits() {
    use crate::decision::{ConsentBoundary, ManagerAction, consent_boundary_from_categories};
    use ah_domain_types::AutoAnswerCategory;

    let answer = ManagerAction::parse(r#"{"action":"answer_blocking_question","answer":"Yes."}"#)
        .expect("answer");
    let steer =
        ManagerAction::parse(r#"{"action":"continue","message":"Work on the parser meanwhile."}"#)
            .expect("continue");
    let permitted = ConsentBoundary::permissive();
    let not_permitted = consent_boundary_from_categories(&[AutoAnswerCategory::Feedback]);

    for held in [true, false] {
        // A permitted answer is delivered, held or not.
        assert_eq!(
            deadline_step(&permitted.evaluate(answer.clone()), held),
            DeadlineStep::Deliver(Box::new(answer.clone())),
            "held={held}"
        );
        // An answer outside the boundary is never delivered.
        assert_eq!(
            deadline_step(&not_permitted.evaluate(answer.clone()), held),
            DeadlineStep::Nothing,
            "held={held}"
        );
    }
    // A steer reaches a session that can take it...
    assert_eq!(
        deadline_step(&not_permitted.evaluate(steer.clone()), false),
        DeadlineStep::Deliver(Box::new(steer.clone()))
    );
    // ...but not one held on the question, under any boundary.
    for boundary in [&permitted, &not_permitted] {
        assert_eq!(
            deadline_step(&boundary.evaluate(steer.clone()), true),
            DeadlineStep::Nothing
        );
    }
}

/// FM-AREQ55: a reframe and a pass-on are carried out at every evaluation,
/// a session held on its question included, under any boundary: they send
/// nothing into the session, so nothing is taken as the question's reply.
///
/// @tag unit
/// @spec specs/Manager-Agent.md#a-sub-agents-question-answer-reframe-or-pass-on-fm-areq55
#[test]
fn test_deadline_step_carries_out_reframe_and_pass_on_at_a_held_question() {
    use crate::decision::{ConsentBoundary, ManagerAction, consent_boundary_from_categories};

    let reframe =
        ManagerAction::parse(r#"{"action":"reframe","reason":"gap","reframed_request_id":"7"}"#)
            .expect("reframe");
    let pass_on = ManagerAction::parse(r#"{"action":"pass_on","reason":"the developer's call"}"#)
        .expect("pass_on");
    for action in [reframe, pass_on] {
        for boundary in [
            ConsentBoundary::permissive(),
            ConsentBoundary::conservative(),
            consent_boundary_from_categories(&[]),
        ] {
            for held in [true, false] {
                assert_eq!(
                    deadline_step(&boundary.evaluate(action.clone()), held),
                    DeadlineStep::Deliver(Box::new(action.clone())),
                    "{:?} held={held} under {boundary:?}",
                    action.kind()
                );
            }
        }
    }
}

/// `time_to_reach` is the first whole millisecond at which `bias_at` has
/// reached the bias, for every curve shape (a zero ramp and a zero defer
/// window included); a non-finite bias or curve, or a time past `Duration`'s
/// range, is never reached rather than a panic.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#deadline-anchored-timing
#[test]
fn test_time_to_reach_is_the_first_millisecond_at_the_bias() {
    let ms = Duration::from_millis(1);
    let curves = [
        AutonomyCurve::default_curve(),
        AutonomyCurve::flat(0.5),
        AutonomyCurve {
            initial: 0.1,
            plateau: 0.9,
            defer_for: secs(3600),
            ramp: Duration::ZERO,
        },
        AutonomyCurve {
            initial: 0.0,
            plateau: 1.0,
            defer_for: Duration::ZERO,
            ramp: secs(7),
        },
        AutonomyCurve {
            initial: 0.2,
            plateau: 0.8,
            defer_for: secs(61),
            ramp: secs(3601),
        },
    ];
    for curve in curves {
        for step in 0..=20 {
            let bias = f64::from(step) / 20.0;
            let Some(at) = curve.time_to_reach(bias) else {
                assert!(
                    curve.bias_at(secs(1_000_000)) < bias,
                    "{curve:?} reaches {bias} but time_to_reach says never"
                );
                continue;
            };
            assert!(
                curve.bias_at(at) >= bias,
                "{curve:?} at {at:?} is below {bias}"
            );
            assert!(
                curve.bias_at_ms(millis(at)) >= bias,
                "{curve:?}: the wire form agrees"
            );
            if !at.is_zero() {
                assert!(
                    curve.bias_at(at - ms) < bias,
                    "{curve:?}: {at:?} is not the first"
                );
            }
        }
    }

    for bad in [f64::NAN, f64::INFINITY] {
        assert_eq!(AutonomyCurve::default_curve().time_to_reach(bad), None);
        let curve = AutonomyCurve {
            initial: bad,
            ..AutonomyCurve::default_curve()
        };
        assert_eq!(curve.time_to_reach(0.5), None);
    }
    let endless = AutonomyCurve {
        initial: 0.0,
        plateau: 1.0,
        defer_for: Duration::MAX,
        ramp: Duration::MAX,
    };
    assert_eq!(endless.time_to_reach(0.5), None);
}

/// Edges of the schedule and the percentile: under `earliest` a tie goes to
/// the deadline; the nearest rank of five times is the fifth; only the
/// latest window of times counts.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#deadline-anchored-timing
#[test]
fn test_schedule_and_percentile_edges() {
    // A 5-minute cache, p90 30 s: fires 210 s in; the elapsed schedule at
    // exactly 210 s ties with it.
    let five = warm(5 * MIN, secs(300));
    assert_eq!(
        evaluation_at(
            AutoAnswerTiming::Earliest,
            T,
            secs(210),
            Some(&five),
            secs(30)
        ),
        Evaluation {
            at_ms: T + 210 * SEC,
            reason: EvaluationReason::CacheDeadline
        },
    );

    let mut times = DecisionTimes::default();
    for n in 1..=5 {
        times.record(secs(n));
    }
    // ceil(0.9 * 5) = 5: the slowest of five.
    assert_eq!(times.p90(), secs(5));

    // Only the latest window counts: after 1000 fast decisions, 20 slow ones
    // are 20% of the window (the 90th is slow) but under 2% of everything
    // recorded (it would be fast).
    let mut times = DecisionTimes::default();
    for _ in 0..1000 {
        times.record(secs(1));
    }
    for _ in 0..20 {
        times.record(secs(50));
    }
    assert_eq!(times.p90(), secs(50));
}
