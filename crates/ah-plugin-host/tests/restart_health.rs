// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! X10 verification: bounded restart backoff, generation-scoped correlation,
//! a single persistent crash-loop transition and stable-interval recovery.

mod support;

use std::time::Duration;

use ah_plugin_host::{
    ChildPhase, CircuitState, FaultKind, HealthTransition, InboundKind, Knob, OutboundCall,
    PersistentReason, RequestError, RequestOptions, Telemetry, ViolationKind,
};
use serde_json::{Value, json};
use support::*;

const INITIAL_MS: u64 = 100;
/// Also the open-circuit cool-down: long enough that the fail-fast request
/// below is certainly sent while the circuit is still open.
const MAX_MS: u64 = 3000;
const JITTER_PERCENT: u64 = 20;
/// Long enough that reading the probe's status right after it became ready
/// certainly happens inside the interval, and strictly longer than the
/// longest backoff.
///
/// That second half is load-bearing. It used to equal `MAX_MS`, and a cool-down
/// at the top of the backoff is then itself long enough to be credited as a
/// stable recovery -- which clears the episode, resetting `attempt` and
/// `restarts_in_episode` to zero, so the next crash starts numbering again at
/// 1. The Linux runners produced exactly that:
///
///   [(1, 84.06ms), (1, 83ms), (2, 184.36ms), (3, 2.6904s), (4, 2.538s)]
///
/// two first attempts with two separate jitter draws of the 80-100 ms initial
/// delay, and the sequence ending at 4 instead of 5. Nothing was wrong with
/// the supervisor: it credited a stable run after `STABLE_MS` of readiness,
/// exactly as asked. The schedule is only deterministic while the stable
/// interval cannot be satisfied by one backoff wait.
const STABLE_MS: u64 = MAX_MS + 1000;

/// Crashes are restarted with bounded, jittered exponential backoff; a
/// response carrying an id from an earlier generation can never complete a
/// request of the current one; reaching the crash threshold emits exactly one
/// persistent crash-loop transition (later probe crashes do not repeat it);
/// and only a child that stays ready for the configured stable-recovery
/// interval clears it — spawning the replacement does not.
#[test]
fn rust_plugin_host_restart_generation_and_stable_recovery() {
    run(
        "rust_plugin_host_restart_generation_and_stable_recovery",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let counter = package.scratch("starts");
            let sink = RecordingSink::new(&log);
            let overrides = [
                (Knob::RestartInitialDelayMs, INITIAL_MS),
                (Knob::RestartMaxDelayMs, MAX_MS),
                (Knob::RestartJitterPercent, JITTER_PERCENT),
                // Wide enough that every crash of this test is inside it, however
                // slow the machine.
                (Knob::CrashWindowMs, 600_000),
                (Knob::MaxCrashes, 3),
                (Knob::RestartBudget, 50),
                (Knob::StableRecoveryMs, STABLE_MS),
                (Knob::MaxInFlight, 4),
                (Knob::QueueCapacity, 8),
                (Knob::HandshakeTimeoutMs, 10_000),
            ];
            let child = key("flaky", "session:1");
            // Starts 3, 4 and 5 crash before the handshake; start 6 is healthy.
            let args = vec![
                "--counter-file".to_owned(),
                arg(&counter),
                "--crash-on-starts".to_owned(),
                "3,4,5".to_owned(),
                "--announce".to_owned(),
            ];
            let host = std::sync::Arc::new(start(
                plan(
                    owner("active-proxy", "session-1"),
                    policy(&overrides),
                    vec![spec(&package, "flaky", "session:1", &args)],
                ),
                &sink,
            ));
            let mut inbound = host.take_inbound(&child).expect("subscribe");
            let first = ready(&host, &child, &log).await;
            check!(log, first == 1, "first generation is 1");

            // Generation 1: a request is left in flight, then the child crashes.
            let in_flight = {
                let host = host.clone();
                let child = child.clone();
                tokio::spawn(async move {
                    host.request(
                        &child,
                        OutboundCall::new("hang", json!({})),
                        RequestOptions::default(),
                    )
                    .await
                })
            };
            let stale_id = loop {
                let message = tokio::time::timeout(SLOW, inbound.recv())
                    .await
                    .expect("announcement")
                    .expect("inbound open");
                if let InboundKind::Notification { method, params, .. } = message.kind {
                    if method == "fixture/received"
                        && params.as_ref().map(|p| p["method"].clone()) == Some(json!("hang"))
                    {
                        break params.expect("params")["id"].clone();
                    }
                }
            };
            log.line(format!("generation 1 in-flight id: {stale_id}"));
            check!(
                log,
                stale_id.as_str().is_some_and(|id| id.starts_with("1:")),
                "ids embed the generation"
            );
            let crashed = host
                .request(
                    &child,
                    OutboundCall::new("exit", json!({"code": 3})),
                    RequestOptions::default(),
                )
                .await;
            log.line(format!("crash request: {crashed:?}"));
            let orphan = in_flight.await.expect("join in-flight");
            log.line(format!("in-flight request after crash: {orphan:?}"));
            check!(
                log,
                matches!(orphan, Err(RequestError::ChildFailed { generation: 1, .. })),
                "the in-flight request fails with its own generation: {orphan:?}"
            );
            check!(
                log,
                sink.transitions(&child).is_empty(),
                "a transient crash is telemetry only"
            );

            // Generation 2: the child replays the generation-1 id with a
            // poisoned result before answering its own request. The stale
            // response must not complete anything; it ends generation 2.
            let second = ready_after(&host, &child, first, &log).await;
            check!(log, second == 2, "second generation is 2 ({second})");
            let replay = host
                .request(
                    &child,
                    OutboundCall::new(
                        "respond_as",
                        json!({"id": stale_id, "result": "STALE", "then_own": true}),
                    ),
                    RequestOptions::default(),
                )
                .await;
            log.line(format!("stale replay outcome: {replay:?}"));
            check!(
                log,
                replay
                    == Err(RequestError::ChildFailed {
                        generation: 2,
                        fault: FaultKind::ProtocolViolation(ViolationKind::StaleGenerationResponse),
                    }),
                "a stale-generation response can never satisfy a current request: {replay:?}"
            );

            // Starts 3..5 crash: the third crash in the window opens the
            // circuit and raises exactly one persistent transition.
            let opened = wait_phase(&host, &child, ChildPhase::Open, SLOW).await;
            check!(log, opened, "circuit opened");
            let fast_fail = host
                .request(
                    &child,
                    OutboundCall::new("echo", json!({})),
                    RequestOptions::default(),
                )
                .await;
            log.line(format!("request while open: {fast_fail:?}"));
            check!(
                log,
                fast_fail
                    == Err(RequestError::CircuitOpen {
                        reason: PersistentReason::CrashThreshold
                    }),
                "an open circuit fails fast: {fast_fail:?}"
            );

            // The half-open probe that finally stays up (start 6).
            let probe = ready_after(&host, &child, second, &log).await;
            let probe_status = host.status(&child).expect("status");
            log.line(format!("probe status: {probe_status:?}"));
            check!(log, probe == 6, "start 6 is the healthy probe ({probe})");
            check!(
                log,
                probe_status.persistent == Some(PersistentReason::CrashThreshold)
                    && probe_status.circuit
                        == CircuitState::HalfOpen {
                            reason: PersistentReason::CrashThreshold
                        },
                "spawning a replacement does not clear the condition: {probe_status:?}"
            );
            let served = host
                .request(
                    &child,
                    OutboundCall::new("echo", json!({"value": "half-open"})),
                    RequestOptions::default(),
                )
                .await;
            check!(
                log,
                served.as_ref().map(|v| v["value"].clone()) == Ok(Value::from("half-open")),
                "a half-open probe serves requests: {served:?}"
            );
            // "No recovery before the stable interval" is asserted below,
            // relative to the probe's ready time (not with a sleep, which an
            // overloaded machine can overshoot).
            sink.wait_until(SLOW, "recovered transition", |events| {
                events.iter().any(|e| {
                    matches!(
                        e.kind,
                        ah_plugin_host::HealthEventKind::Transition(
                            HealthTransition::Recovered { .. }
                        )
                    )
                })
            })
            .await;

            let transitions = sink.transitions(&child);
            log.line(format!("transitions: {transitions:?}"));
            check!(
                log,
                transitions.len() == 2,
                "exactly one raise and one clear: {transitions:?}"
            );
            check!(
                log,
                transitions[0].1
                    == HealthTransition::CrashLoop {
                        reason: PersistentReason::CrashThreshold,
                        crashes_in_window: 3,
                        restarts_in_episode: 3,
                    },
                "the raise happens at the third crash: {:?}",
                transitions[0].1
            );
            check!(
                log,
                transitions[1].1
                    == HealthTransition::Recovered {
                        stable_for: Duration::from_millis(STABLE_MS)
                    },
                "the clear is a stable recovery: {:?}",
                transitions[1].1
            );
            let probe_ready_at = sink
                .telemetry(&child)
                .into_iter()
                .find(|(_, generation, t)| {
                    *generation == probe && matches!(t, Telemetry::Ready { .. })
                })
                .map(|(at, _, _)| at)
                .expect("probe ready telemetry");
            let stable_for = transitions[1].0.duration_since(probe_ready_at).unwrap_or_default();
            log.line(format!(
                "recovered {stable_for:?} after the probe became ready"
            ));
            check!(
                log,
                stable_for >= Duration::from_millis(STABLE_MS - 20),
                "recovery only after the stable interval ({stable_for:?})"
            );
            let recovered = host.status(&child).expect("status");
            check!(
                log,
                recovered.persistent.is_none() && recovered.circuit == CircuitState::Closed,
                "recovery closes the circuit: {recovered:?}"
            );

            // Every restart delay respects the bounded, jittered backoff.
            let schedule: Vec<(u32, Duration, bool)> = sink
                .telemetry(&child)
                .into_iter()
                .filter_map(|(_, _, t)| match t {
                    Telemetry::RestartScheduled {
                        attempt,
                        delay,
                        probe,
                    } => Some((attempt, delay, probe)),
                    _ => None,
                })
                .collect();
            log.line(format!("restart schedule: {schedule:?}"));
            check!(
                log,
                schedule.len() == 5,
                "five restarts were scheduled: {schedule:?}"
            );
            for (attempt, delay, probe) in &schedule {
                let nominal = if *probe {
                    MAX_MS
                } else {
                    (INITIAL_MS << (attempt - 1)).min(MAX_MS)
                };
                let low = Duration::from_millis(nominal * (100 - JITTER_PERCENT) / 100);
                let high = Duration::from_millis(nominal);
                check!(
                    log,
                    *delay >= low && *delay <= high && *delay <= Duration::from_millis(MAX_MS),
                    "attempt {attempt} delay {delay:?} outside [{low:?}, {high:?}]"
                );
                check!(
                    log,
                    *probe == (*attempt >= 3),
                    "attempts from the threshold on are probes"
                );
            }
            // Jitter de-synchronises restarts: the probe cool-downs share one
            // nominal delay, so identical jittered values for all of them
            // would mean the jitter source is constant (probability of a
            // coincidence with a working generator: about 1e-6).
            let probe_delays: Vec<Duration> = schedule
                .iter()
                .filter(|(_, _, probe)| *probe)
                .map(|(_, delay, _)| *delay)
                .collect();
            // Two conditions, reported apart: a run with too few probe
            // cool-downs to compare says nothing about the jitter source,
            // and conflating the two reports "jitter varies between
            // restarts" for a schedule whose delays plainly differ.
            //
            // Two is the floor because it is what the comparison below
            // needs, not because the scenario always schedules two. How many
            // of the five restarts are probes depends on where the crash
            // episode boundary falls, and that moves with machine load:
            // `probe == (attempt >= 3)` counts attempts *within an episode*,
            // and the attempt counter restarts when a new episode begins.
            // The generation-2 `StaleGenerationResponse` lands in the first
            // episode on a fast machine (uptime ~100 ms, attempts run 1..5,
            // three probes) and opens a second one on a loaded CI runner
            // (uptime ~4 s, attempts 1, 1, 2, 3, 4, two probes). Both are
            // healthy runs -- `schedule.len() == 5`, the crash-loop raise at
            // the third crash and the stable recovery all hold either way --
            // so a test that pins the probe count to either number fails on
            // the other host. An earlier `>= 3` failed on CI for exactly
            // this reason.
            check!(
                log,
                probe_delays.len() >= 2,
                "comparing jitter needs at least two probe cool-downs, got {}: {probe_delays:?}",
                probe_delays.len()
            );
            check!(
                log,
                probe_delays.windows(2).any(|pair| pair[0] != pair[1]),
                "jitter varies between restarts: {probe_delays:?}"
            );
            let episodes: std::collections::BTreeSet<u64> = sink
                .for_child(&child)
                .iter()
                .filter(|e| matches!(e.kind, ah_plugin_host::HealthEventKind::Transition(_)))
                .map(|e| e.generation.crash_episode)
                .collect();
            check!(
                log,
                episodes.len() == 1,
                "raise and clear share one crash episode: {episodes:?}"
            );

            host.shutdown().await;
            check!(
                log,
                !sink.transitions(&child).iter().any(|(_, t)| *t == HealthTransition::Retired),
                "no retirement transition after recovery"
            );
        },
    );
}
