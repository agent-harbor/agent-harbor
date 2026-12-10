// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Halt Discovery HD-AREQ2 — class 1: a session the LLM proxy has stopped
//! hearing from.
//!
//! Validates specs/Halt-Discovery.md § "Session silence detection" ("A
//! silence incident is written to the session's AHR and delivered through the
//! notification channel… One incident is raised per silent period; new LLM
//! traffic closes it") and specs/Agent-Notification-Channel.md § "1. Halting
//! and stall detection" and § Security.
//!
//! ## The layer, and why it is this one
//!
//! Every test drives the **production** `ProductionProxySilenceNotifier` —
//! the publisher the launcher hands the recorder — into a real migrated
//! SQLite queue, and reads the result back with `read_from`, the call
//! `ah agent notifications` makes. The properties under test are properties of that
//! path: admission (a process that runs no proxy detector must not be
//! admitting the kind), the coalescing key that makes "one incident per
//! silent period" true, the retraction new traffic performs, and the trust
//! boundary of the summary.
//!
//! @tag notifications
//! @tag agent-notification-channel
//! @tag anti-halting
//! @tag halt-discovery
//! @tag integration
//! @spec specs/Halt-Discovery.md
//! @spec specs/Agent-Notification-Channel.md

#[path = "support/agent_queue_harness.rs"]
mod support;

use std::time::Duration;

use ah_notification_routing::{
    AdmissionAllowlist, AgentSessionProgress, NO_EVENT_SEEN, NotificationEvent, PROXY_SILENCE,
    ProductionProxySilenceNotifier, ProxySilence, ProxySilenceNotifier, RETRACTION_SOURCE,
    SilencePublished, Trust, proxy_silence_correlation_id, proxy_silence_summary,
    register_proxy_silence_producer,
};
use support::{QueueHarness, TestLog};

const ORG: &str = "org-1";

/// The silent session, and the session whose agent is told: a session's own
/// silence is reported to that session.
const SESSION: &str = "ses_agent";

const SOURCE: &str = "executor:builder-02";

/// A queue armed the way a process that records a session behind a watching
/// proxy arms it: class 1's silence kind, and nothing else.
async fn armed() -> (QueueHarness, ProductionProxySilenceNotifier) {
    let mut allowlist = AdmissionAllowlist::new();
    register_proxy_silence_producer(&mut allowlist);
    let harness = QueueHarness::with_allowlist(allowlist).await;
    let notifier = ProductionProxySilenceNotifier::new(
        AgentSessionProgress::new(harness.queue.clone(), SOURCE),
        ORG,
        SESSION,
        SESSION,
    );
    (harness, notifier)
}

async fn drain(harness: &QueueHarness) -> Vec<NotificationEvent> {
    harness
        .queue
        .read_from(ORG, SESSION, NO_EVENT_SEEN)
        .await
        .expect("read the session's queue")
}

/// A gate that reports the subject session waiting for its account's
/// rate-limit reset (`RAR5`).
struct WaitingUntil(Option<u64>);

#[async_trait::async_trait]
impl ah_notification_routing::RateLimitWaitGate for WaitingUntil {
    async fn waiting_until(&self, _org_id: &str, _session_id: &str) -> Option<u64> {
        self.0
    }
}

fn silence(incident: &str, class: &str) -> ProxySilence {
    ProxySilence {
        incident_id: incident.to_string(),
        class: class.to_string(),
        silent: Duration::from_secs(600),
        detail: "POST responses -> 200".to_string(),
    }
}

/// A silent period is one line, and the next LLM request retracts it.
///
/// @tag halt-discovery
#[tokio::test]
async fn test_proxy_silence_is_one_line_per_period_that_new_traffic_retracts() {
    let mut log = TestLog::new("proxy-silence-one-line-per-period");
    let (harness, notifier) = armed().await;

    notifier
        .publish_silence(&silence("sil-1", "awaiting_tool"))
        .await
        .expect("publish the incident");
    let events = drain(&harness).await;
    log.record(format!("after opening: {events:#?}"));
    assert_eq!(events.len(), 1, "one incident per silent period");
    assert_eq!(events[0].kind.as_str(), PROXY_SILENCE);
    assert_eq!(events[0].trust, Trust::Substrate);
    assert_eq!(
        events[0].correlation_id.as_deref(),
        Some(proxy_silence_correlation_id(SESSION, "sil-1").as_str()),
        "the coalescing key is the session and the period"
    );
    assert!(
        events[0].summary.contains("awaiting_tool"),
        "the class is in the summary: {}",
        events[0].summary
    );
    assert!(
        events[0].summary.contains("no known halting mechanism explains it"),
        "every silence that reaches the channel is one nothing explains — a silence an open \
         Anti-Halting Monitor incident explains is linked in the AHR and never published: {}",
        events[0].summary
    );

    // New traffic closes it: the standing line is retracted, not repeated.
    let opened = events[0].id;
    notifier.withdraw_silence("sil-1").await.expect("withdraw");
    let events = drain(&harness).await;
    log.record(format!("after closing: {events:#?}"));
    assert_eq!(events.len(), 2, "the retraction is its own entry");
    assert_eq!(events[1].source, RETRACTION_SOURCE);
    assert_eq!(
        events[1].supersedes,
        Some(opened),
        "it retracts that period"
    );
    assert_eq!(events[1].trust, Trust::Substrate);

    // A second withdrawal has nothing to retract, which is not an error: a
    // session that starts talking again must not cost the reader a line.
    notifier
        .withdraw_silence("sil-1")
        .await
        .expect("a second withdrawal is a no-op");
    assert_eq!(drain(&harness).await.len(), 2);

    // The next silent period is a new condition to read about, so it stands
    // on its own key rather than coalescing onto the one just retracted.
    notifier
        .publish_silence(&silence("sil-2", "turn_ended"))
        .await
        .expect("publish the next period");
    let events = drain(&harness).await;
    log.record(format!("after the next period: {events:#?}"));
    assert_eq!(events.len(), 3);
    assert_eq!(
        events[2].correlation_id.as_deref(),
        Some(proxy_silence_correlation_id(SESSION, "sil-2").as_str())
    );
}

/// The summary quotes only the fields it is given, and adds nothing.
///
/// **This does not establish that `detail` is free of the agent's text** —
/// it cannot, because the payload here is hand-built. That property belongs
/// to the proxy, which composes `detail` from a closed vocabulary, and is
/// proved where it is decided:
/// `llm_api_proxy::traffic_capture::tests::the_exchange_detail_carries_no_text_the_agent_wrote`
/// over the function, and
/// `llm_api_proxy::silence::tests::a_hostile_request_target_reaches_no_incident`
/// end to end over a real hostile request target.
///
/// What this test owns is the other half: that composing the summary
/// introduces nothing beyond the class, the elapsed time, the session and
/// that detail — the boundary `specs/Agent-Notification-Channel.md`
/// § Security draws.
///
/// @tag security
/// @tag halt-discovery
#[tokio::test]
async fn test_proxy_silence_summary_adds_nothing_to_the_fields_it_is_given() {
    let mut log = TestLog::new("proxy-silence-summary-trust");
    let (harness, notifier) = armed().await;
    notifier
        .publish_silence(&silence("sil-4", "error_returned"))
        .await
        .expect("publish");

    let events = drain(&harness).await;
    log.record(format!("{events:#?}"));
    let summary = &events[0].summary;
    assert_eq!(events[0].trust, Trust::Substrate);
    assert!(summary.contains(SESSION), "{summary}");
    assert!(summary.contains("error_returned"), "{summary}");
    assert!(summary.contains("POST responses -> 200"), "{summary}");
    assert!(
        summary.contains("10m") || summary.contains("10 minutes"),
        "the elapsed silence is stated: {summary}"
    );
    // And nothing else: every word of the summary comes from a field above
    // or from this function's own prose, so a field that were tainted would
    // be the proxy's bug, not this layer's.
    let composed = proxy_silence_summary(SESSION, &silence("sil-4", "error_returned"));
    assert_eq!(
        summary, &composed,
        "the queue stored exactly what was composed"
    );
}

/// Default-deny: a process that runs no proxy silence detector never
/// registers the kind, and an incident from one is refused at admission.
///
/// @tag security
/// @tag halt-discovery
#[tokio::test]
async fn test_proxy_silence_is_admitted_only_where_its_producer_is_registered() {
    let _log = TestLog::new("proxy-silence-default-deny");
    let harness = QueueHarness::default_deny().await;
    let notifier = ProductionProxySilenceNotifier::new(
        AgentSessionProgress::new(harness.queue.clone(), SOURCE),
        ORG,
        SESSION,
        SESSION,
    );
    let refusal = notifier
        .publish_silence(&silence("sil-5", "turn_ended"))
        .await
        .expect_err("an unregistered kind is refused at admission");
    assert!(
        refusal.contains(PROXY_SILENCE),
        "the refusal names the kind: {refusal}"
    );
    assert!(drain(&harness).await.is_empty());
}

/// A session waiting out a provider rate limit is silent on purpose, and a
/// halt alarm would be exactly the false alarm that made the existing
/// `complete_stall` signal unpublishable.
///
/// @tag halt-discovery
#[tokio::test]
async fn test_proxy_silence_is_suppressed_during_a_rate_limit_wait_out() {
    let mut log = TestLog::new("proxy-silence-rate-limit-wait");
    let mut allowlist = AdmissionAllowlist::new();
    register_proxy_silence_producer(&mut allowlist);
    let harness = QueueHarness::with_allowlist(allowlist).await;
    let progress = AgentSessionProgress::new(harness.queue.clone(), SOURCE)
        .with_rate_limit_wait_gate(std::sync::Arc::new(WaitingUntil(Some(1_760_000_600_000))));

    let outcome = progress
        .publish_proxy_silence(ORG, SESSION, SESSION, &silence("sil-6", "turn_ended"))
        .await
        .expect("publish");
    log.record(format!("{outcome:?}"));
    assert_eq!(outcome, SilencePublished::SuppressedDuringRateLimitWait);
    assert!(
        drain(&harness).await.is_empty(),
        "a deliberate wait-out costs the reader no line"
    );
}

/// HD-AREQ6 (H7 D6): an overload-resume episode that took every scheduled
/// attempt is published once, through the same production notifier the
/// recorder holds, as one `trust: substrate` class-1
/// `overload.resume.exhausted` line correlated by the session and the
/// episode, whose summary states only what Agent Harbor computed. It is
/// admitted only where the overload-resume producer is registered.
///
/// @tag halt-discovery
#[tokio::test]
async fn test_an_exhausted_overload_resume_is_one_class_one_line() {
    let mut log = TestLog::new("overload-resume-exhausted-one-line");
    let mut allowlist = AdmissionAllowlist::new();
    register_proxy_silence_producer(&mut allowlist);
    ah_notification_routing::register_overload_resume_producer(&mut allowlist);
    let harness = QueueHarness::with_allowlist(allowlist).await;
    let notifier = ProductionProxySilenceNotifier::new(
        AgentSessionProgress::new(harness.queue.clone(), SOURCE),
        ORG,
        SESSION,
        SESSION,
    );
    let exhausted = ah_notification_routing::OverloadResumeExhausted {
        episode_id: "seq-7#1".to_string(),
        attempts: 3,
        held: Duration::from_secs(3_600),
    };
    notifier
        .publish_overload_resume_exhausted(&exhausted)
        .await
        .expect("publish the exhaustion");
    let events = drain(&harness).await;
    log.record(format!("{events:#?}"));
    assert_eq!(events.len(), 1, "one line per exhausted episode");
    let line = &events[0];
    assert_eq!(
        line.kind.as_str(),
        ah_notification_routing::OVERLOAD_RESUME_EXHAUSTED
    );
    assert_eq!(line.trust, Trust::Substrate);
    assert_eq!(
        line.correlation_id.as_deref(),
        Some(
            ah_notification_routing::overload_resume_exhausted_correlation_id(SESSION, "seq-7#1")
                .as_str()
        )
    );
    assert_eq!(
        line.summary,
        ah_notification_routing::overload_resume_exhausted_summary(SESSION, &exhausted)
    );
    assert!(
        line.summary.contains("3 wakes") && line.summary.contains("seq-7#1"),
        "the summary names the attempts and the episode: {}",
        line.summary
    );

    // Default-deny: without the producer's registrar the line is refused.
    let mut silence_only = AdmissionAllowlist::new();
    register_proxy_silence_producer(&mut silence_only);
    let refusing = QueueHarness::with_allowlist(silence_only).await;
    let refused = ProductionProxySilenceNotifier::new(
        AgentSessionProgress::new(refusing.queue.clone(), SOURCE),
        ORG,
        SESSION,
        SESSION,
    )
    .publish_overload_resume_exhausted(&exhausted)
    .await
    .expect_err("an unregistered kind is refused at admission");
    assert!(
        refused.contains(ah_notification_routing::OVERLOAD_RESUME_EXHAUSTED),
        "the refusal names the kind: {refused}"
    );
}
