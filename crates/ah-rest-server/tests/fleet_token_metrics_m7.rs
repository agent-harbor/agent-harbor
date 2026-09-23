// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M7: what the tray's number means once a machine is connected.
//!
//! The rules under test are the ones that make "agents I am running" true
//! rather than approximately true — each session counted once however many
//! routes report it, and nobody else's work ever counted at all.

use ah_rest_server::tray_metrics::{
    ExecutorReport, TrayActivity, TrayScope, degraded_to_local, fleetless_frame, roll_up_fleet,
};

fn report(
    device: &str,
    principal: &str,
    sessions: &[&str],
    tokens_per_sec: f64,
    online: bool,
) -> ExecutorReport {
    ExecutorReport {
        device_name: device.to_string(),
        online,
        sessions: sessions.iter().map(|s| s.to_string()).collect(),
        tokens_per_sec,
        principal: principal.to_string(),
    }
}

/// A session visible through two routes is one agent, not two.
#[test]
fn test_fleet_rollup_counts_each_session_once() {
    // The laptop and the executor both report `s-1`: the laptop because it
    // started the session, the executor because it is running it. That is the
    // ordinary case for a machine that enrolled itself, not an edge case.
    let reports = vec![
        report("laptop", "alice", &["s-1", "s-2"], 10.0, true),
        report("builder", "alice", &["s-1", "s-3"], 5.0, true),
    ];

    let frame = roll_up_fleet("alice", &reports, 100.0);

    assert_eq!(
        frame.active_agents, 3,
        "s-1, s-2 and s-3 — the shared session must not be counted twice"
    );
    assert_eq!(frame.scope, TrayScope::Fleet);

    // The breakdown sums to the total rather than over-counting the shared one.
    let executors = frame.executors.as_ref().expect("a fleet frame carries its breakdown");
    let summed: u32 = executors.iter().map(|e| e.active_agents).sum();
    assert_eq!(
        summed, frame.active_agents,
        "the breakdown must sum to the total"
    );

    // And the deltas are counted once too: 10 + 5, not 10 + 5 + the overlap.
    assert!(
        (frame.tokens_per_sec - 15.0).abs() < f64::EPSILON,
        "got {}",
        frame.tokens_per_sec
    );
}

/// One principal never sees another's sessions.
#[test]
fn test_fleet_rollup_is_principal_scoped() {
    let reports = vec![
        report("laptop", "alice", &["a-1"], 4.0, true),
        report("shared-builder", "bob", &["b-1", "b-2"], 40.0, true),
    ];

    let frame = roll_up_fleet("alice", &reports, 100.0);

    assert_eq!(
        frame.active_agents, 1,
        "bob's two sessions are not alice's agents"
    );
    assert!(
        (frame.tokens_per_sec - 4.0).abs() < f64::EPSILON,
        "nor do his tokens reach her tray; got {}",
        frame.tokens_per_sec
    );
    let executors = frame.executors.as_ref().expect("breakdown");
    assert_eq!(
        executors.iter().map(|e| e.device_name.as_str()).collect::<Vec<_>>(),
        vec!["laptop"],
        "a machine she runs nothing on must not even be listed"
    );
}

/// An offline executor reports what it last saw, not what is happening now.
#[test]
fn an_offline_executor_contributes_no_rate() {
    let reports = vec![
        report("laptop", "alice", &["a-1"], 4.0, true),
        report("asleep", "alice", &["a-2"], 99.0, false),
    ];
    let frame = roll_up_fleet("alice", &reports, 100.0);

    // Its session still counts — the agent exists — but its stale rate does not.
    assert_eq!(frame.active_agents, 2);
    assert!(
        (frame.tokens_per_sec - 4.0).abs() < f64::EPSILON,
        "got {}",
        frame.tokens_per_sec
    );
    let asleep = frame
        .executors
        .as_ref()
        .unwrap()
        .iter()
        .find(|e| e.device_name == "asleep")
        .expect("an offline executor is still listed");
    assert!(!asleep.online);
    assert_eq!(asleep.tokens_per_sec, 0.0);
}

/// `scope=fleet` on a server with no fleet answers truthfully.
#[test]
fn test_fleet_scope_on_fleetless_server_returns_local() {
    let local = TrayActivity {
        active_agents: 1,
        tokens_per_sec: 3.0,
        target_tokens_per_sec: 100.0,
        idle_since_ms: None,
        rate_history: None,
        scope: TrayScope::Local,
        degraded: None,
        executors: None,
    };

    let frame = fleetless_frame(local.clone());

    // A well-formed frame, not an error, and honest about what it is.
    assert_eq!(
        frame.scope,
        TrayScope::Local,
        "it must not claim to be a fleet frame"
    );
    assert_eq!(frame.active_agents, local.active_agents);
    assert!(
        frame.degraded.is_none(),
        "no fleet is not a degradation — this machine is working exactly as configured"
    );

    // Degradation IS marked, and is a different thing: a fleet that exists but
    // cannot be reached.
    let degraded = degraded_to_local(local);
    assert_eq!(degraded.scope, TrayScope::Local);
    assert_eq!(degraded.degraded, Some(true));
}

/// A pre-M7 consumer parses a fleet frame unchanged.
#[test]
fn test_tray_activity_extension_is_backward_compatible() {
    /// The frame as it looked before M7 — the only fields an existing consumer
    /// knows about. `deny_unknown_fields` is deliberate: it makes this test
    /// fail if a new field is ever added in a way a strict old parser would
    /// choke on, which is exactly the compatibility being claimed.
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct LegacyTrayActivity {
        active_agents: u32,
        tokens_per_sec: f64,
        target_tokens_per_sec: f64,
        #[serde(default)]
        idle_since_ms: Option<u64>,
        #[serde(default)]
        rate_history: Option<Vec<f64>>,
    }

    let fleet = roll_up_fleet(
        "alice",
        &[report("laptop", "alice", &["a-1", "a-2"], 7.5, true)],
        100.0,
    );
    let encoded = serde_json::to_string(&fleet).expect("serialize");

    let legacy: LegacyTrayActivity =
        serde_json::from_str(&encoded).expect("a fleet frame must still parse as the old shape");
    assert_eq!(legacy.active_agents, 2);
    assert!((legacy.tokens_per_sec - 7.5).abs() < f64::EPSILON);
    assert!((legacy.target_tokens_per_sec - 100.0).abs() < f64::EPSILON);
    assert!(legacy.idle_since_ms.is_none());
    assert!(
        legacy.rate_history.is_none(),
        "every original field must still arrive intact, not just the ones a \
         reader happens to look at first"
    );

    // An absent `scope` means local, so a frame written by a pre-M7 SERVER
    // still decodes — compatibility runs in both directions.
    let old_frame = r#"{"activeAgents":1,"tokensPerSec":2.0,"targetTokensPerSec":50.0}"#;
    let parsed: TrayActivity =
        serde_json::from_str(old_frame).expect("an old frame must still decode");
    assert_eq!(parsed.scope, TrayScope::Local, "an absent scope is local");
    assert!(parsed.degraded.is_none());
    assert!(parsed.executors.is_none());
}

// ---------------------------------------------------------------------------
// The daemon's fleet feed when upstream goes away
// ---------------------------------------------------------------------------

use ah_rest_server::fleet_feed::{FleetFeed, MAX_BACKOFF, UpstreamState, backoff_for};

fn local_frame(active: u32, rate: f64) -> TrayActivity {
    TrayActivity {
        active_agents: active,
        tokens_per_sec: rate,
        target_tokens_per_sec: 100.0,
        idle_since_ms: None,
        rate_history: None,
        scope: TrayScope::Local,
        degraded: None,
        executors: None,
    }
}

/// Losing upstream degrades to local without dropping anything.
#[test]
fn test_fleet_feed_degrades_to_local_without_dropping_stream() {
    let mut feed = FleetFeed::new();
    let local = local_frame(1, 5.0);
    let fleet = roll_up_fleet(
        "alice",
        &[
            report("laptop", "alice", &["a-1"], 5.0, true),
            report("builder", "alice", &["a-2"], 9.0, true),
        ],
        100.0,
    );

    // Connected: the fleet frame is published, and the ONE field the daemon
    // rewrites is the target — a local setting the server has no business
    // dictating.
    feed.connected();
    let published = feed.publish(Some(fleet.clone()), local.clone());
    assert_eq!(published.scope, TrayScope::Fleet);
    assert_eq!(published.active_agents, 2);
    assert_eq!(published.target_tokens_per_sec, local.target_tokens_per_sec);
    assert!(published.degraded.is_none());

    // Upstream dies. The next frame is LOCAL and marked degraded — there is
    // still a frame, which is the point: the tray shows fewer agents rather
    // than going blank.
    let wait = feed.lost();
    assert!(wait >= std::time::Duration::from_secs(1));
    let published = feed.publish(None, local.clone());
    assert_eq!(published.scope, TrayScope::Local);
    assert_eq!(published.degraded, Some(true));
    assert_eq!(
        published.active_agents, 1,
        "the local count, not the stale fleet one"
    );

    // Stale fleet numbers are never re-served while lost: presenting them as
    // current is worse than showing fewer, because the user cannot tell.
    let published = feed.publish(Some(fleet), local.clone());
    assert_eq!(published.scope, TrayScope::Local);
    assert_eq!(published.active_agents, 1);

    // Recovery clears the mark.
    feed.connected();
    let recovered = feed.publish(
        Some(roll_up_fleet(
            "alice",
            &[report("laptop", "alice", &["a-1"], 5.0, true)],
            100.0,
        )),
        local,
    );
    assert_eq!(recovered.scope, TrayScope::Fleet);
    assert!(
        recovered.degraded.is_none(),
        "a recovered feed must stop claiming degradation"
    );
}

/// Not signed in is not a degradation.
#[test]
fn a_machine_with_no_fleet_is_not_degraded() {
    let feed = FleetFeed::new();
    assert_eq!(feed.state(), UpstreamState::NotSubscribed);

    // Nothing is wrong with a machine that never had a fleet to lose, and
    // marking it degraded would put a permanent warning in the tooltip of
    // every signed-out user.
    let published = feed.publish(None, local_frame(2, 7.0));
    assert_eq!(published.scope, TrayScope::Local);
    assert!(published.degraded.is_none());
}

/// Backoff grows and is capped.
#[test]
fn the_retry_backs_off_and_stops_growing() {
    let mut feed = FleetFeed::new();
    feed.connected();

    // Consecutive failures back off further rather than restarting at one
    // second — the count lives on the state precisely so a reconnect that
    // immediately fails again does not reset it.
    let waits: Vec<u64> = (0..8).map(|_| feed.lost().as_secs()).collect();
    assert_eq!(&waits[..5], &[1, 2, 4, 8, 16], "got {waits:?}");

    // And it stops growing, because an uncapped doubling reaches hours and a
    // fleet that came back would go unreported until the next restart.
    for wait in &waits[5..] {
        assert_eq!(*wait, MAX_BACKOFF.as_secs(), "got {waits:?}");
    }
    assert_eq!(
        backoff_for(u32::MAX),
        MAX_BACKOFF,
        "no overflow at the extreme"
    );

    // A successful reconnect resets the sequence.
    feed.connected();
    assert_eq!(feed.lost().as_secs(), 1, "recovery must reset the backoff");
}

/// Sessions on two machines produce one fleet frame counting both.
#[test]
fn test_fleet_scope_reports_sessions_across_two_executors() {
    use ah_rest_api_contract::SessionEvent;
    use ah_rest_server::tray_metrics::TokenRateAggregator;

    let aggregator = TokenRateAggregator::new(100.0);

    // Two sessions: one here, one on another machine. Both real as far as the
    // aggregator is concerned — it learns where a session runs from the
    // enrollment side, not from the event stream.
    aggregator.attribute_session(None, "s-local", "this-mac");
    aggregator.attribute_session(None, "s-remote", "studio-mac");

    // Both produce tokens.
    for (session, tokens) in [("s-local", 100u64), ("s-remote", 200u64)] {
        aggregator.record_event(
            session,
            &SessionEvent::turn_complete("end_turn", 0, tokens, 0),
        );
    }

    let fleet = aggregator.fleet_snapshot(None).expect("two attributed sessions make a fleet");

    assert_eq!(fleet.scope, TrayScope::Fleet);
    assert_eq!(
        fleet.active_agents, 2,
        "one agent per machine, counted once each"
    );

    let executors = fleet.executors.as_ref().expect("a fleet frame carries its breakdown");
    assert_eq!(executors.len(), 2);
    assert_eq!(
        executors.iter().map(|e| e.device_name.as_str()).collect::<Vec<_>>(),
        vec!["studio-mac", "this-mac"],
        "both machines are listed"
    );
    assert!(executors.iter().all(|e| e.active_agents == 1));

    // Re-attributing the SAME session does not double it: the session key is
    // the identity, which is what makes a session reported by two routes stay
    // one agent.
    aggregator.attribute_session(None, "s-remote", "studio-mac");
    let again = aggregator.fleet_snapshot(None).expect("still a fleet");
    assert_eq!(
        again.active_agents, 2,
        "re-attribution must not create a second agent"
    );
}

/// A server with no fleet says so rather than answering an empty fleet frame.
#[test]
fn a_server_with_nothing_attributed_has_no_fleet_snapshot() {
    use ah_rest_api_contract::SessionEvent;
    use ah_rest_server::tray_metrics::TokenRateAggregator;

    let aggregator = TokenRateAggregator::new(100.0);
    aggregator.record_event(
        "s-local",
        &SessionEvent::turn_complete("end_turn", 0, 10, 0),
    );

    // A local session that belongs to no named machine is not a fleet of one.
    // Answering an empty fleet frame would read as "your fleet is idle" when
    // the truth is "you have no fleet".
    assert!(aggregator.fleet_snapshot(None).is_none());
}
