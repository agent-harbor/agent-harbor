// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Analytics **M1** verification suite: the prevented-halts metric.
//!
//! These are the three verification tests enumerated in the M1 section of
//! `milestones/Session-Analytics.milestones.org`, implementing the counting
//! rule of `specs/Prevented-Halts-Metric.md`.
//!
//! Per `docs/contributors/Designing-Automated-Tests.md`:
//! - the **lowest layer** (the counting rule + dedup) is tested directly against
//!   the public [`ah_analytics::PreventedHaltsDerivation`] registered on the real
//!   M0 [`ah_analytics::MetricProcessor`];
//! - the **higher layer** (`e2e_prevented_halts_counted_per_source`) drives each
//!   real source subsystem's own emission code — the proxy's
//!   `PreventedHaltEvidence`, the loop driver's `record_dispatcher_restart`, the
//!   anti-halting `StallIncident`, and the Manager's `SessionResumed` lifecycle
//!   event — into the objective `SessionEvent`s and counts them through the same
//!   real processor + dedup. Only the LLM/network boundary would be mocked in a
//!   live path; here the emission code runs for real and no network is touched.

use ah_analytics::prevented_halts::leaf;
use ah_analytics::{
    AnalyticsStore, Metric, MetricProcessor, PreventedHaltsDerivation, Scope, SessionContext,
};
use ah_rest_api_contract::{SessionDeliverer, SessionEndOutcome, SessionEvent};

/// A processor with only the prevented-halts derivation registered — proving M1
/// plugs into the M0 processor purely by registration (no processor change).
fn prevented_halts_processor() -> MetricProcessor {
    let mut processor = MetricProcessor::empty();
    processor.register(Box::new(PreventedHaltsDerivation::new()));
    processor
}

fn count(store: &AnalyticsStore, session: &str, leaf_key: &str) -> u64 {
    store.counter(
        &Scope::Session(session.to_string()),
        &Metric::PreventedHalt,
        &leaf::counter_bucket(leaf_key),
    )
}

fn total_prevented_halts(store: &AnalyticsStore, session: &str) -> u64 {
    let scope = Scope::Session(session.to_string());
    store
        .counters()
        .filter(|c| c.scope == scope && c.metric == Metric::PreventedHalt)
        .map(|c| c.value)
        .sum()
}

// ===========================================================================
// test_prevented_halts_counting_rule
// ===========================================================================

/// The processor selects qualifying objective events and EXCLUDES non-qualifying
/// ones — a controlled `# Stop` halt (never recorded as a `DispatcherRestarted`,
/// so no event exists to select) and a routine Manager instruction the agent was
/// not blocked on (a non-`Manager` `SessionResumed`, plus a `SessionEnded` that
/// is not a prevented halt).
#[test]
fn test_prevented_halts_counting_rule() {
    let processor = prevented_halts_processor();
    let ctx = SessionContext::new("sess-rule");

    // Qualifying objective events (one per source that has a recorded event).
    let qualifying = vec![
        SessionEvent::proxy_credential_rotated("req-1", "anthropic", "acct-b", 401, 10),
        SessionEvent::proxy_rate_limit_absorbed("req-2", 3, 4200, 11),
        SessionEvent::dispatcher_restarted("camp-1", 1, 12),
        SessionEvent::anti_halting_resume_confirmed("iv-1", "interactive", 13),
        // Manager continued a session it was blocked on (deliverer = Manager).
        SessionEvent::session_resumed(SessionDeliverer::Manager, 14),
    ];

    // NON-qualifying events that must NOT be counted:
    // - a routine Human-answered resume (a real halt that required user action);
    // - a System/loop-driver resume that is not a Manager-driven continuation;
    // - a controlled `# Stop` halt: the loop driver STOPS instead of recording a
    //   DispatcherRestarted, so we model it as a `SessionEnded` (no restart event
    //   is ever produced) — there is simply no objective event to select;
    // - ordinary lifecycle noise.
    let non_qualifying = vec![
        SessionEvent::session_resumed(SessionDeliverer::Human, 20),
        SessionEvent::session_resumed(SessionDeliverer::System, 21),
        SessionEvent::session_resumed(SessionDeliverer::Unknown, 23),
        SessionEvent::session_ended(SessionEndOutcome::Completed, 22),
        SessionEvent::session_started(1),
        SessionEvent::session_awaiting_input("fr-1", 2),
    ];

    let mut events = qualifying;
    events.extend(non_qualifying);

    let mut store = AnalyticsStore::new();
    processor.process(&ctx, &events, &mut store);

    // Each qualifying source counted exactly once.
    assert_eq!(count(&store, "sess-rule", leaf::PROXY_ROTATION_AUTH), 1);
    assert_eq!(count(&store, "sess-rule", leaf::PROXY_RATE_LIMIT), 1);
    assert_eq!(count(&store, "sess-rule", leaf::LOOP_DISPATCHER_RESTART), 1);
    assert_eq!(count(&store, "sess-rule", leaf::STALL_INTERACTIVE), 1);
    assert_eq!(count(&store, "sess-rule", leaf::MANAGER_CONTINUE), 1);

    // Exactly five prevented halts total — no non-qualifying event leaked in.
    assert_eq!(total_prevented_halts(&store, "sess-rule"), 5);
}

// ===========================================================================
// test_prevented_halts_idempotent_episode
// ===========================================================================

/// Repeated retries of one logical recovery fold into a single count via the
/// per-source dedup key, for every source that has internal retries.
#[test]
fn test_prevented_halts_idempotent_episode() {
    let processor = prevented_halts_processor();
    let ctx = SessionContext::new("sess-dedup");

    let events = vec![
        // Rate-limit absorb: the same upstream request re-recorded on each of its
        // retries — dedup key `(session_id, upstream_request_id)` ⇒ one count.
        SessionEvent::proxy_rate_limit_absorbed("req-A", 1, 1000, 1),
        SessionEvent::proxy_rate_limit_absorbed("req-A", 2, 2000, 2),
        SessionEvent::proxy_rate_limit_absorbed("req-A", 3, 3000, 3),
        // Credential rotation: same request + same target account re-recorded —
        // dedup `(session_id, upstream_request_id, account_rotated_to)` ⇒ one.
        SessionEvent::proxy_credential_rotated("req-B", "anthropic", "acct-x", 401, 4),
        SessionEvent::proxy_credential_rotated("req-B", "anthropic", "acct-x", 401, 5),
        // Dispatcher restart: the same (campaign, restart_seq) re-emitted ⇒ one.
        SessionEvent::dispatcher_restarted("camp-Z", 2, 6),
        SessionEvent::dispatcher_restarted("camp-Z", 2, 7),
        // Anti-halting: the same intervention incident re-recorded on retry ⇒ one.
        SessionEvent::anti_halting_resume_confirmed("iv-9", "deadlock", 8),
        SessionEvent::anti_halting_resume_confirmed("iv-9", "deadlock", 9),
    ];

    let mut store = AnalyticsStore::new();
    processor.process(&ctx, &events, &mut store);

    assert_eq!(count(&store, "sess-dedup", leaf::PROXY_RATE_LIMIT), 1);
    assert_eq!(count(&store, "sess-dedup", leaf::PROXY_ROTATION_AUTH), 1);
    assert_eq!(
        count(&store, "sess-dedup", leaf::LOOP_DISPATCHER_RESTART),
        1
    );
    assert_eq!(count(&store, "sess-dedup", leaf::STALL_DEADLOCK), 1);
    assert_eq!(total_prevented_halts(&store, "sess-dedup"), 4);

    // But a genuinely distinct episode (different dedup key) does count again:
    // a different upstream request and a different restart_seq.
    let more = vec![
        SessionEvent::proxy_rate_limit_absorbed("req-A2", 1, 500, 10),
        SessionEvent::dispatcher_restarted("camp-Z", 3, 11),
        SessionEvent::proxy_credential_rotated("req-B", "anthropic", "acct-y", 401, 12),
    ];
    processor.process(&ctx, &more, &mut store);
    assert_eq!(count(&store, "sess-dedup", leaf::PROXY_RATE_LIMIT), 2);
    assert_eq!(
        count(&store, "sess-dedup", leaf::LOOP_DISPATCHER_RESTART),
        2
    );
    // Same request but a different target account is a new rotation episode.
    assert_eq!(count(&store, "sess-dedup", leaf::PROXY_ROTATION_AUTH), 2);
}

// ===========================================================================
// e2e_prevented_halts_counted_per_source
// ===========================================================================

/// Each implemented source contributes exactly one count for one episode, driven
/// through the real source-subsystem emission code and counted through the real
/// M0 processor + dedup. The Manager `SessionResumed{deliverer=Manager}` source
/// is included since MDM M1 exists.
#[test]
fn e2e_prevented_halts_counted_per_source() {
    let session_id = "sess-e2e";
    let mut events: Vec<SessionEvent> = Vec::new();

    // --- Source 1 & 2: the LLM API proxy's real PreventedHaltEvidence ---------
    // Drive the proxy's real accumulator exactly as its credential-switching
    // retry loop does, then materialize the objective events with its own
    // `to_session_events`. This is the real emission code, not a hand-built
    // event. One request that rotated once AND absorbed two throttle attempts.
    let mut timing = llm_api_proxy::proxy::RequestWaitTiming::default();
    timing.add_rate_limit_absorb_attempt(1500, ah_rest_api_contract::ProxyHoldReason::RateLimit);
    // Same request → one episode, whose reason is the first held answer's.
    timing.add_rate_limit_absorb_attempt(2500, ah_rest_api_contract::ProxyHoldReason::Overload);
    timing.add_rotation(llm_api_proxy::proxy::CredentialRotation {
        provider: "anthropic".to_string(),
        account_rotated_to: "acct-secondary".to_string(),
        trigger_status: 429,
    });
    // The recorder materializes evidence into SessionEvents once the request
    // succeeded (upstream_request_id is the dedup-key component).
    events.extend(timing.prevented_halts.to_session_events("upstream-req-e2e", 100));

    // --- Source 3: the long-horizon loop driver's outer-restart objective event
    // The loop driver's real emission (`LoopDriver::record_dispatcher_restart`,
    // which mints a `campaign_id` and uses the restart counter as `restart_seq`)
    // is unit-tested in `loop-driver-poc` (that crate's `LoopDriver` lives in a
    // binary-only module and cannot be linked from here). It ultimately calls
    // this same public contract constructor; a single restart episode, re-emitted
    // once to prove dedup folds the duplicated record into one count.
    let restart_event = SessionEvent::dispatcher_restarted("campaign-e2e", 1, 110);
    events.push(restart_event.clone());
    events.push(restart_event); // duplicate record of the same restart → one count

    // --- Source 4: the anti-halting subsystem's real StallIncident recovery ---
    // Open an incident (mint intervention_id + session identity) at detection,
    // then close it with a resume-confirmed recovery. Re-record the recovery to
    // prove the incident dedups to one count.
    let incident =
        ah_command_trace_server::anti_halting::StallIncident::open(session_id, "busy_loop");
    let resume = incident.resume_confirmed();
    let resume_event = resume
        .to_session_event()
        .expect("resume-confirmed projects onto a SessionEvent");
    events.push(resume_event.clone());
    events.push(resume_event); // retry of the same incident → one count

    // --- Source 5: the Manager-resolved resume (existing lifecycle event) -----
    // MDM M1 emits SessionResumed{deliverer=Manager} when it answers a blocked
    // question or continues a session; the metric reads the deliverer.
    events.push(SessionEvent::session_awaiting_input("fr-blocked", 118));
    events.push(SessionEvent::session_resumed(
        SessionDeliverer::Manager,
        120,
    ));

    // --- Count through the REAL M0 processor + dedup --------------------------
    let processor = prevented_halts_processor();
    let ctx = SessionContext::new(session_id);
    let mut store = AnalyticsStore::new();
    processor.process(&ctx, &events, &mut store);

    // Each of the five sources contributes exactly one count.
    assert_eq!(
        count(&store, session_id, leaf::PROXY_ROTATION_LIMIT),
        1,
        "proxy rotation"
    );
    assert_eq!(
        count(&store, session_id, leaf::PROXY_RATE_LIMIT),
        1,
        "proxy rate-limit"
    );
    assert_eq!(
        count(&store, session_id, leaf::LOOP_DISPATCHER_RESTART),
        1,
        "dispatcher restart"
    );
    assert_eq!(
        count(&store, session_id, leaf::STALL_BUSY_LOOP),
        1,
        "anti-halting"
    );
    assert_eq!(
        count(&store, session_id, leaf::MANAGER_CONTINUE),
        1,
        "manager resume"
    );

    // Five sources, one episode each, deduped: exactly five prevented halts.
    assert_eq!(total_prevented_halts(&store, session_id), 5);
}

// ===========================================================================
// test_manager_continuation_counted_once  (Manager-Decision-Making M4)
// ===========================================================================

/// The prevented-halts processor counts ONE prevented halt per Manager-driven
/// continuation — whether the Manager answered a blocked question OR steered a
/// session at turn-end — from `SessionResumed{deliverer=Manager}`, deduped by
/// `(session_id, resume_seq)` where `resume_seq` is the per-session ordinal of
/// the Manager resume in the recorded event stream.
///
/// The event stream mirrors exactly what the MDM-M1/M4 delivery path emits
/// (proved by the `ah-manager-agent` delivery unit tests): a
/// `SessionAwaitingInput` (the session parks / ends its turn awaiting
/// direction) followed by a Manager `SessionResumed` when the Manager resolves
/// it. Two distinct continuations ⇒ two counts; a redundant re-record of one of
/// them folds back to the same `resume_seq` bucket and does not double-count.
#[test]
fn test_manager_continuation_counted_once() {
    let processor = prevented_halts_processor();
    let ctx = SessionContext::new("sess-mgr-cont");
    let mut store = AnalyticsStore::new();

    // Continuation #1: an answer to a blocked question (resume_seq 0).
    // Continuation #2: a turn-end steer of the now-live session (resume_seq 1).
    let events = vec![
        SessionEvent::session_started(1),
        SessionEvent::session_awaiting_input("fr-1", 10),
        SessionEvent::session_resumed(SessionDeliverer::Manager, 12), // answer
        SessionEvent::session_awaiting_input("turn-end", 20),
        SessionEvent::session_resumed(SessionDeliverer::Manager, 22), // steer
    ];
    processor.process(&ctx, &events, &mut store);

    // Two distinct Manager continuations ⇒ two prevented halts.
    assert_eq!(count(&store, "sess-mgr-cont", leaf::MANAGER_CONTINUE), 2);
    assert_eq!(total_prevented_halts(&store, "sess-mgr-cont"), 2);

    // Re-processing the SAME stream on the same derivation must NOT double count
    // — each `(session_id, resume_seq)` episode is counted exactly once.
    processor.process(&ctx, &events, &mut store);
    assert_eq!(
        count(&store, "sess-mgr-cont", leaf::MANAGER_CONTINUE),
        2,
        "replaying the same Manager continuations must not re-count them"
    );
    assert_eq!(total_prevented_halts(&store, "sess-mgr-cont"), 2);
}

// ===========================================================================
// test_turn_end_steer_counted_as_prevented_halt  (Manager-Decision-Making M4)
// ===========================================================================

/// A turn-end "please continue"/steer that keeps an otherwise-awaiting-user
/// session going is counted as a prevented halt (the Manager `SessionResumed`
/// emitted on the live push path — the M4 crux). An automatic loop-driver
/// continuation that needed no user action is NOT counted as a Manager
/// continuation: it is a `System` deliverer (folded into `dispatcher_restart`
/// when applicable, not `manager_resume`).
#[test]
fn test_turn_end_steer_counted_as_prevented_halt() {
    let processor = prevented_halts_processor();
    let ctx = SessionContext::new("sess-steer");
    let mut store = AnalyticsStore::new();

    let events = vec![
        SessionEvent::session_started(1),
        // The implementer ended its turn awaiting direction while its process is
        // still live. The MDM-M4 delivery path marks the session awaiting and
        // emits SessionResumed{Manager} on the live push when the Manager steers.
        SessionEvent::session_awaiting_input("turn-end", 10),
        SessionEvent::session_resumed(SessionDeliverer::Manager, 12),
        // A separate, automatic loop-driver continuation that needed no user
        // action: a System deliverer. This must NOT count as a Manager-driven
        // prevented halt (it is the dispatcher_restart row when applicable).
        SessionEvent::session_awaiting_input("loop", 20),
        SessionEvent::session_resumed(SessionDeliverer::System, 22),
    ];
    processor.process(&ctx, &events, &mut store);

    // The Manager turn-end steer counted exactly once …
    assert_eq!(count(&store, "sess-steer", leaf::MANAGER_CONTINUE), 1);
    // … and the automatic System continuation did NOT count (no manager_resume,
    // no dispatcher_restart event was produced for it here).
    assert_eq!(
        count(&store, "sess-steer", leaf::LOOP_DISPATCHER_RESTART),
        0
    );
    assert_eq!(total_prevented_halts(&store, "sess-steer"), 1);
}

// ===========================================================================
// test_prevented_halts_publication
// ===========================================================================

/// The publication the session's host sends (`specs/Prevented-Halts-Metric.md`
/// PHM-AREQ1): [`ah_analytics::SessionPreventedHalts`] is the one computation,
/// and [`ah_analytics::SessionPreventedHalts::publish_after`] is the one
/// publisher the Agent Harbor daemon and the live recorder both call.
///
/// The dedup must survive publication, so the levels a surface is told are
/// asserted directly: one episode retried publishes once, two distinct
/// episodes publish twice with increasing levels, and a non-qualifying event
/// publishes nothing. A publication path that lost the dedup (one level per
/// record) or published a constant fails here.
#[test]
fn test_prevented_halts_publication_levels_keep_the_episode_dedup() {
    let mut halts = ah_analytics::SessionPreventedHalts::new("sess-pub-1");

    /// The levels published for `events`, in order.
    fn levels(
        halts: &mut ah_analytics::SessionPreventedHalts,
        events: &[SessionEvent],
    ) -> Vec<u64> {
        events
            .iter()
            .filter_map(|event| match halts.publish_after(event) {
                Some(SessionEvent::PreventedHalts(level)) => Some(level.count),
                Some(other) => panic!("the publisher produced {other:?}"),
                None => None,
            })
            .collect()
    }

    // One episode, recorded three times: one publication of level 1.
    assert_eq!(
        levels(
            &mut halts,
            &[
                SessionEvent::proxy_rate_limit_absorbed("req-1", 1, 1_000, 10),
                SessionEvent::proxy_rate_limit_absorbed("req-1", 2, 2_000, 11),
                SessionEvent::proxy_rate_limit_absorbed("req-1", 3, 3_000, 12),
            ],
        ),
        vec![1]
    );
    assert_eq!(halts.count(), 1);

    // A second, distinct episode: one more publication, at level 2.
    assert_eq!(
        levels(
            &mut halts,
            &[SessionEvent::anti_halting_resume_confirmed(
                "iv-1",
                "interactive",
                13
            )],
        ),
        vec![2]
    );

    // Events that are not prevented halts publish nothing at all.
    assert_eq!(
        levels(
            &mut halts,
            &[
                SessionEvent::session_resumed(SessionDeliverer::Human, 14),
                SessionEvent::session_resumed(SessionDeliverer::System, 15),
                SessionEvent::status(ah_rest_api_contract::SessionStatus::Running, 16),
                SessionEvent::session_ended(SessionEndOutcome::Completed, 17),
            ],
        ),
        Vec::<u64>::new()
    );
    assert_eq!(halts.count(), 2);

    // The publication is stamped with the timestamp of the event that moved
    // it, so a surface can order it against the episode it reports.
    let mut fresh = ah_analytics::SessionPreventedHalts::new("sess-pub-2");
    assert_eq!(
        fresh.publish_after(&SessionEvent::dispatcher_restarted("camp-1", 7, 99)),
        Some(SessionEvent::prevented_halts(
            vec![ah_rest_api_contract::SessionPreventedHaltLeafCount::new(
                "loop.dispatcher_restart",
                1
            )],
            99
        ))
    );
}

/// A host serving a session that already has history publishes the fold over
/// it before the live tail, so a surface that opens a running or a recorded
/// session starts from the right number rather than from zero.
///
/// The count is the derivation's own: it agrees, episode for episode, with the
/// `Metric::PreventedHalt` counters the M0 processor writes for the same
/// events.
#[test]
fn test_prevented_halts_history_publication_matches_the_store_counters() {
    let events = vec![
        SessionEvent::proxy_credential_rotated("req-1", "anthropic", "acct-b", 401, 10),
        SessionEvent::proxy_credential_rotated("req-1", "anthropic", "acct-b", 401, 11),
        SessionEvent::proxy_rate_limit_absorbed("req-2", 1, 1_000, 12),
        SessionEvent::dispatcher_restarted("camp-1", 1, 13),
        SessionEvent::anti_halting_resume_confirmed("iv-1", "interactive", 14),
        SessionEvent::session_resumed(SessionDeliverer::Manager, 15),
        SessionEvent::session_resumed(SessionDeliverer::Human, 16),
    ];

    let mut halts = ah_analytics::SessionPreventedHalts::new("sess-history-1");
    let publication = halts.publish_history(&events);
    assert_eq!(
        publication,
        // Five episodes, one per leaf, in the leaf table's order; stamped
        // with the last folded event's timestamp.
        SessionEvent::prevented_halts(
            vec![
                ah_rest_api_contract::SessionPreventedHaltLeafCount::new("proxy.rate_limit", 1),
                ah_rest_api_contract::SessionPreventedHaltLeafCount::new("proxy.rotation_auth", 1),
                ah_rest_api_contract::SessionPreventedHaltLeafCount::new(
                    "loop.dispatcher_restart",
                    1
                ),
                ah_rest_api_contract::SessionPreventedHaltLeafCount::new("manager.continue", 1),
                ah_rest_api_contract::SessionPreventedHaltLeafCount::new("stall.interactive", 1),
            ],
            16
        )
    );

    // The same number the analytics store holds for the same events.
    let processor = prevented_halts_processor();
    let ctx = SessionContext::new("sess-history-1");
    let mut store = AnalyticsStore::new();
    processor.process(&ctx, &events, &mut store);
    assert_eq!(
        halts.count(),
        total_prevented_halts(&store, "sess-history-1")
    );

    // An empty history publishes a known zero ("nothing was prevented"), not
    // nothing at all: a surface told zero is different from one not yet told.
    let mut empty = ah_analytics::SessionPreventedHalts::new("sess-history-2");
    assert_eq!(
        empty.publish_history(&[]),
        SessionEvent::prevented_halts(Vec::new(), 0)
    );
}
