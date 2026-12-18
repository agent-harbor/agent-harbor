// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests of the cache-warmth tracker (`crate::cache_warmth`).
//!
//! Stand-ins, and why each is needed:
//! - The clock. [`ManualWarmthClock`] is the tracker's injectable clock, so
//!   lifetimes of minutes pass instantly. [`UnwakingClock`] is a clock whose
//!   sleeps never end: it isolates the recompute TRIGGERS under test (an
//!   `LlmRequest` event, a status change, a plan-state change) from the
//!   timer, which would otherwise publish the same transition on its own.
//! - The account's auth mode comes from [`FixedAuthModes`] and its plan
//!   state from [`SnapshotPlanStates`] over ah-credentials' real
//!   `InMemoryLimitSnapshots` per-window source, instead of a credential
//!   registry on disk and the daemon database's limit windows; the
//!   usage-credits rule itself is ah-credentials' own
//!   (`LimitSnapshotSource::draws_on_usage_credits`).
//! - Histories come from [`GatedHistory`] in the list test: a source whose
//!   loads wait on a gate the test opens, so the test can hold loads in
//!   flight and count how many run at once, which a real store answering
//!   in microseconds would never show.
//! - Events are handed to the tracker as the session store would
//!   ([`SessionEventObserver::observe`]); everything after that is the real
//!   tracker, catalog, price table and `ah_llm_cost::warmth`.

use std::sync::Mutex as StdMutex;

use ah_credentials::account_limits::WindowKind;
use ah_credentials::{InMemoryLimitSnapshots, RateLimitInfo};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    LlmApiStyle, LlmProviderConfig, RuntimeConfig, RuntimeType, SessionLinks,
    SessionLlmRequestCapture, SessionLlmRequestEvent, SessionStatus, TaskInfo, TokenUsage, VcsInfo,
    WorkspaceInfo,
};

use super::*;

/// 2027-01-15T08:00:00Z, the anchor of every case.
const T0: i64 = 1_800_000_000;

fn at(secs: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(T0 + secs, 0).expect("valid time")
}

/// A clock whose sleeps never end (module docs).
#[derive(Debug)]
struct UnwakingClock(StdMutex<DateTime<Utc>>);

impl UnwakingClock {
    fn set(&self, now: DateTime<Utc>) {
        *self.0.lock().unwrap() = now;
    }
}

impl WarmthClock for UnwakingClock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock().unwrap()
    }

    fn sleep_until(&self, _at: DateTime<Utc>) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(std::future::pending())
    }
}

/// A Claude Code session on `claude-sonnet-4-5`; `api_endpoint` gives it its
/// own Anthropic endpoint and key (`llmProvider`).
fn claude_session(id: &str, api_endpoint: bool) -> Session {
    Session {
        cost: None,
        id: id.to_string(),
        org_id: None,
        project_id: None,
        task: TaskInfo {
            prompt: "warmth".to_string(),
            attachments: HashMap::new(),
            labels: HashMap::new(),
        },
        agent: AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "2.1.300".to_string(),
            },
            model: "claude-sonnet-4-5".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: WorkspaceInfo {
            branch_id: None,
            continuous_snapshots: None,
            transport: None,
            snapshot_provider: "in_place".to_string(),
            snapshot_preference: Vec::new(),
            mount_path: "/tmp/warmth".to_string(),
            host: None,
            devcontainer_details: None,

            bound_clone: None,
        },
        vcs: VcsInfo {
            repo_url: None,
            branch: None,
            commit: None,
        },
        sandbox: None,
        llm_provider: api_endpoint.then(|| LlmProviderConfig {
            api_style: LlmApiStyle::Anthropic,
            base_url: "https://api.anthropic.com".parse().unwrap(),
            api_key: "test-key".to_string(),
            api_key_is_placeholder: true,
            model: None,
        }),
        status: SessionStatus::Running,
        created_at: at(-60),
        updated_at: at(-60),
        started_at: Some(at(-60)),
        ended_at: None,
        parent_session_ids: Vec::new(),
        continues_from: None,
        forked_from: None,
        agentharborfs_branch_id: None,
        base_snapshot: None,
        starting_point_selection: None,
        starting_point_fallback_reason: None,
        head_snapshot: None,
        activity: Default::default(),
        description: None,
        handle: None,
        withheld: Vec::new(),
        manager: None,
        links: SessionLinks {
            self_link: format!("/api/v1/sessions/{id}"),
            events: format!("/api/v1/sessions/{id}/events"),
            logs: format!("/api/v1/sessions/{id}/logs"),
        },
        priority: Default::default(),
        origin_front_end: Default::default(),
        allowed_tools: None,
    }
}

/// A session-tied captured request at `secs` that wrote (or read) a
/// 50,000-token prefix, served by the account `account`.
fn llm_request(secs: i64, read: bool, account: Option<&str>) -> SessionEvent {
    let usage = TokenUsage {
        source: ah_rest_api_contract::TokenUsageSource::ProxyResponse,
        input_tokens: Some(100),
        output_tokens: Some(200),
        cache_read_input_tokens: Some(if read { 50_000 } else { 0 }),
        cache_creation_input_tokens: Some(if read { 0 } else { 50_000 }),
        ..TokenUsage::default()
    };
    SessionEvent::LlmRequest(SessionLlmRequestEvent {
        model: b"claude-sonnet-4-5".to_vec(),
        message_count: 2,
        response_summary: Vec::new(),
        has_tool_calls: false,
        usage: Some(Arc::new(usage)),
        serving_credential_account: account.map(|name| name.as_bytes().to_vec()),
        is_session_tied: true,
        timestamp: u64::try_from((T0 + secs) * 1000).unwrap(),
        capture: Some(Arc::new(SessionLlmRequestCapture {
            session_id: None,
            task_id: None,
            provider_host: Some(b"api.anthropic.com".to_vec()),
            cache_observation: None,
            exchange_id: None,
        })),
    })
}

/// The account's windows while it draws on usage credits: the 5-hour plan
/// window spent with its reset ahead, the overage window still allowing.
fn usage_credit_windows(now: DateTime<Utc>) -> InMemoryLimitSnapshots {
    let window = |percent: u8| RateLimitInfo {
        usage_percent: Some(percent),
        reset_at: Some(now + ChronoDuration::hours(2)),
        observed_at: now,
        ..RateLimitInfo::default()
    };
    InMemoryLimitSnapshots::new()
        .with_window(
            AgentSoftware::Claude,
            "sub",
            WindowKind::Rolling5h,
            window(100),
        )
        .with_window(
            AgentSoftware::Claude,
            "sub",
            WindowKind::Overage,
            window(10),
        )
}

/// The next update, waiting for it (the timer publishes on its own task).
async fn next_update(
    updates: &mut broadcast::Receiver<SessionCacheWarmthEvent>,
) -> SessionCacheWarmthEvent {
    tokio::time::timeout(std::time::Duration::from_secs(10), updates.recv())
        .await
        .expect("a cache_warmth update within 10 s")
        .expect("the update channel is open")
}

/// The only update broadcast since the last call, failing on none or more.
fn only_update(
    updates: &mut broadcast::Receiver<SessionCacheWarmthEvent>,
) -> SessionCacheWarmthEvent {
    let first = updates.try_recv().expect("exactly one cache_warmth update, got none");
    if let Ok(second) = updates.try_recv() {
        panic!("exactly one cache_warmth update, got also {second:?} after {first:?}");
    }
    first
}

fn no_update(updates: &mut broadcast::Receiver<SessionCacheWarmthEvent>) {
    if let Ok(update) = updates.try_recv() {
        panic!("no cache_warmth update expected, got {update:?}");
    }
}

/// The per-session store recomputes its estimate on an `LlmRequest` event, a
/// status change and a plan-state change, and keeps exactly one wake-up per
/// session, at its next timed transition: the end of the reach margin while
/// warm, then the deadline.
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#where-it-lives
#[tokio::test]
async fn test_warmth_store_recomputes_on_llm_request_and_status() {
    // --- The triggers, with a clock whose timer never fires.
    let clock = Arc::new(UnwakingClock(StdMutex::new(at(0))));
    let plan_states = Arc::new(SnapshotPlanStates::new(InMemoryLimitSnapshots::new()));
    let tracker = CacheWarmthTracker::builder()
        .clock(clock.clone())
        .auth_modes(Arc::new(FixedAuthModes(HashMap::from([(
            "claude:sub".to_string(),
            AuthMode::Subscription,
        )]))))
        .plan_states(plan_states.clone(), None)
        .build();
    let mut updates = tracker.subscribe();
    let session = claude_session("s-sub", false);
    // A session with nothing to estimate from has no estimate.
    assert_eq!(
        tracker.session_warmth(&session, || async { Vec::new() }).await,
        None
    );

    // An LlmRequest: a subscription within plan, the catalog's 1-hour default.
    tracker.observe("s-sub", &llm_request(0, false, Some("sub")));
    tracker.settled().await;
    let warm = only_update(&mut updates);
    assert_eq!(warm.session_id, "s-sub");
    assert_eq!(warm.cache_warmth.state, CacheWarmthState::Warm);
    assert_eq!(warm.cache_warmth.deadline, Some(at(3600)));
    assert_eq!(warm.cache_warmth.anchor, Some(at(0)));
    assert_eq!(
        warm.cache_warmth.surface.as_deref(),
        Some("claude-code-subscription")
    );
    assert_eq!(warm.cache_warmth.source, Some(CacheWarmthSource::Capture));
    // Exactly one wake-up: where the 3-minute reach margin of a 1-hour cache
    // begins.
    let margin_end = |deadline: DateTime<Utc>, margin: i64| {
        deadline - ChronoDuration::seconds(margin) + ChronoDuration::milliseconds(1)
    };
    assert_eq!(
        tracker.scheduled_wake_ups(),
        vec![("s-sub".to_string(), margin_end(at(3600), 180))]
    );
    // The list/detail read agrees with what was broadcast.
    assert_eq!(
        tracker.session_warmth(&session, || async { Vec::new() }).await,
        Some(warm.cache_warmth.clone())
    );

    // A plan-state change: the account now draws on usage credits, which
    // drops Claude Code's main conversation to five minutes.
    clock.set(at(10));
    plan_states.replace(usage_credit_windows(at(10)));
    tracker.plan_state_changed(None, Some("claude:sub"));
    tracker.settled().await;
    let credits = only_update(&mut updates);
    assert_eq!(credits.cache_warmth.state, CacheWarmthState::Warm);
    assert_eq!(credits.cache_warmth.deadline, Some(at(300)));
    assert_eq!(
        credits.cache_warmth.surface.as_deref(),
        Some("claude-code-short")
    );
    assert_eq!(
        tracker.scheduled_wake_ups(),
        vec![("s-sub".to_string(), margin_end(at(300), 60))]
    );
    // A plan-state "change" of another account recomputes nothing here.
    tracker.plan_state_changed(None, Some("claude:other"));
    tracker.settled().await;
    no_update(&mut updates);

    // Time passes the deadline, but this clock's timer never fires: nothing
    // is published until something makes the store recompute.
    clock.set(at(400));
    tracker.settled().await;
    no_update(&mut updates);
    // A status change does.
    tracker.observe(
        "s-sub",
        &SessionEvent::status(
            SessionStatus::Completed,
            u64::try_from((T0 + 400) * 1000).unwrap(),
        ),
    );
    tracker.settled().await;
    let cold = only_update(&mut updates);
    assert_eq!(cold.cache_warmth.state, CacheWarmthState::Cold);
    assert_eq!(cold.cache_warmth.deadline, Some(at(300)));
    assert_eq!(tracker.scheduled_wake_ups(), Vec::new());

    // The next turn's request reads the prefix again: warm, from it.
    tracker.observe("s-sub", &llm_request(450, true, Some("sub")));
    tracker.settled().await;
    let rewarmed = only_update(&mut updates);
    assert_eq!(rewarmed.cache_warmth.state, CacheWarmthState::Warm);
    assert_eq!(rewarmed.cache_warmth.anchor, Some(at(450)));
    assert_eq!(rewarmed.cache_warmth.deadline, Some(at(750)));

    // --- The timer, on the injectable clock.
    let clock = Arc::new(ManualWarmthClock::new(at(0)));
    let tracker = CacheWarmthTracker::builder().clock(clock.clone()).build();
    let mut updates = tracker.subscribe();
    let session = claude_session("s-key", true);
    assert_eq!(
        tracker.session_warmth(&session, || async { Vec::new() }).await,
        None
    );
    tracker.observe("s-key", &llm_request(0, false, None));
    tracker.settled().await;
    let warm = only_update(&mut updates);
    // An API key: the 5-minute default.
    assert_eq!(
        (warm.cache_warmth.state, warm.cache_warmth.deadline),
        (CacheWarmthState::Warm, Some(at(300)))
    );
    assert_eq!(
        tracker.scheduled_wake_ups(),
        vec![("s-key".to_string(), margin_end(at(300), 60))]
    );
    // Short of the wake-up nothing happens.
    clock.set(at(240));
    tracker.settled().await;
    no_update(&mut updates);
    // Past it, the store publishes `expiring` and moves its one wake-up to
    // the deadline.
    clock.set(at(241));
    let expiring = next_update(&mut updates).await;
    tracker.settled().await;
    no_update(&mut updates);
    assert_eq!(
        (expiring.cache_warmth.state, expiring.cache_warmth.deadline),
        (CacheWarmthState::Expiring, Some(at(300)))
    );
    assert_eq!(
        tracker.scheduled_wake_ups(),
        vec![("s-key".to_string(), at(300))]
    );
    // At the deadline: `cold`, once, and nothing left to wake for.
    clock.set(at(300));
    let cold = next_update(&mut updates).await;
    tracker.settled().await;
    no_update(&mut updates);
    assert_eq!(
        (cold.cache_warmth.state, cold.cache_warmth.deadline),
        (CacheWarmthState::Cold, Some(at(300)))
    );
    assert_eq!(tracker.scheduled_wake_ups(), Vec::new());
    clock.set(at(3_600));
    tracker.settled().await;
    no_update(&mut updates);
}

/// A tracker that has seen no event of a session installs it from the
/// history a read hands it, and records the learned-lifetime samples that
/// history holds once, however often it is replayed.
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#sources-in-order-of-precedence
#[tokio::test]
async fn test_warmth_store_learns_gap_samples_from_history_once() {
    let db = Arc::new(ah_local_db::Database::open_in_memory().await.expect("database"));
    let clock = Arc::new(ManualWarmthClock::new(at(2_000)));
    let samples = Arc::new(DatabaseGapSamples::new(Arc::clone(&db)));
    let tracker = CacheWarmthTracker::builder()
        .clock(clock.clone())
        .gap_samples(samples.clone())
        .build();
    // xAI's API is a `learned` surface.
    let mut session = claude_session("s-xai", true);
    session.agent.agent.software = AgentSoftware::Grok;
    session.agent.model = "grok-4".to_string();
    if let Some(provider) = session.llm_provider.as_mut() {
        provider.base_url = "https://api.x.ai".parse().unwrap();
        provider.api_style = LlmApiStyle::OpenAi;
    }
    let xai = |secs: i64, read: bool| {
        let SessionEvent::LlmRequest(mut request) = llm_request(secs, read, None) else {
            unreachable!()
        };
        request.model = b"grok-4".to_vec();
        Arc::make_mut(request.capture.as_mut().unwrap()).provider_host = Some(b"api.x.ai".to_vec());
        // OpenAI-style usage: cached tokens are part of the input.
        request.usage = Some(Arc::new(TokenUsage {
            source: ah_rest_api_contract::TokenUsageSource::ProxyResponse,
            input_tokens: Some(50_100),
            output_tokens: Some(200),
            input_cached_tokens: Some(if read { 50_000 } else { 0 }),
            ..TokenUsage::default()
        }));
        SessionEvent::LlmRequest(request)
    };
    // A write, a hit 60 s later, a miss 900 s after that.
    let history = vec![xai(0, false), xai(60, true), xai(960, false)];
    let estimate = tracker.session_warmth(&session, || async { history.clone() }).await;
    let estimate = estimate.expect("an estimate");
    assert_eq!(estimate.surface.as_deref(), Some("xai"));
    assert_eq!(estimate.confidence, CacheWarmthConfidence::Learned);
    tracker.settled().await;
    // Persisting runs in the background.
    let mut stored = Vec::new();
    for _ in 0..200 {
        stored = samples.recent(ah_local_db::DEFAULT_TENANT_ID, 10).await.unwrap();
        if stored.len() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let pairs: Vec<(u64, bool)> = stored.iter().map(|row| (row.gap_secs, row.hit)).collect();
    // Newest first; the write before the first request has no gap.
    assert_eq!(pairs, vec![(900, false), (60, true)]);

    // A second tracker over the same database replays the same history:
    // the samples stay two.
    let replay = CacheWarmthTracker::builder().clock(clock).gap_samples(samples.clone()).build();
    replay.session_warmth(&session, || async { history.clone() }).await;
    replay.settled().await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(
        samples.recent(ah_local_db::DEFAULT_TENANT_ID, 10).await.unwrap().len(),
        2
    );
}

/// Claude Code's status-line report as Agent Harbor's command forwards it.
fn agent_cache_report(secs: i64, warm: bool, expires_in: Option<i64>) -> SessionEvent {
    SessionEvent::AgentCacheReport(ah_rest_api_contract::SessionAgentCacheReportEvent {
        warm,
        ttl_secs: Some(3600),
        expires_at: expires_in.map(|delta| u64::try_from(T0 + delta).unwrap()),
        recache_tokens_if_cold: Some(48_000),
        timestamp: u64::try_from((T0 + secs) * 1000).unwrap(),
    })
}

/// The agent's report outranks the captured traffic: after a captured
/// request (deadline an hour after it), a report made after that request
/// moves the published deadline to the report's `expires_at`, with source
/// `agent`; a later request supersedes it again until the agent reports; a
/// report alone, with nothing captured, is an estimate.
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#sources-in-order-of-precedence
#[tokio::test]
async fn test_warmth_store_takes_the_agent_report_over_captured_traffic() {
    let clock = Arc::new(UnwakingClock(StdMutex::new(at(0))));
    let tracker = CacheWarmthTracker::builder()
        .clock(clock.clone())
        .auth_modes(Arc::new(FixedAuthModes(HashMap::from([(
            "claude:sub".to_string(),
            AuthMode::Subscription,
        )]))))
        .build();
    let mut updates = tracker.subscribe();

    // The server knows the sessions (their agent, model and endpoint) before
    // their events arrive, as it does every session it lists.
    for id in ["s-sub", "s-report-only"] {
        let session = claude_session(id, false);
        assert_eq!(
            tracker.session_warmth(&session, || async { Vec::new() }).await,
            None
        );
    }

    tracker.observe("s-sub", &llm_request(0, false, Some("sub")));
    tracker.settled().await;
    let captured = only_update(&mut updates);
    assert_eq!(
        captured.cache_warmth.source,
        Some(CacheWarmthSource::Capture)
    );
    assert_eq!(captured.cache_warmth.deadline, Some(at(3600)));

    clock.set(at(30));
    tracker.observe("s-sub", &agent_cache_report(20, true, Some(3590)));
    tracker.settled().await;
    let reported = only_update(&mut updates);
    assert_eq!(reported.cache_warmth.source, Some(CacheWarmthSource::Agent));
    assert_eq!(reported.cache_warmth.deadline, Some(at(3590)));
    assert_eq!(reported.cache_warmth.state, CacheWarmthState::Warm);
    assert_eq!(reported.cache_warmth.prefix_tokens, Some(48_000));

    // A newer request: the report no longer describes the cache.
    clock.set(at(120));
    tracker.observe("s-sub", &llm_request(100, true, Some("sub")));
    tracker.settled().await;
    let superseded = only_update(&mut updates);
    assert_eq!(
        superseded.cache_warmth.source,
        Some(CacheWarmthSource::Capture)
    );
    assert_eq!(superseded.cache_warmth.deadline, Some(at(3700)));

    // A report with nothing captured is an estimate of its own.
    tracker.observe("s-report-only", &agent_cache_report(110, true, Some(400)));
    tracker.settled().await;
    let alone = only_update(&mut updates);
    assert_eq!(alone.session_id, "s-report-only");
    assert_eq!(alone.cache_warmth.source, Some(CacheWarmthSource::Agent));
    assert_eq!(alone.cache_warmth.deadline, Some(at(400)));
}

/// Agent activity at `secs`: a thought, which the activity-only source
/// anchors on.
fn activity(secs: i64) -> SessionEvent {
    SessionEvent::thought(
        "working".to_string(),
        None,
        u64::try_from((T0 + secs) * 1000).unwrap(),
    )
}

/// The `model_selected` event a session emits when its agent reports or
/// acknowledges `model`.
fn model_selected(secs: i64, model: &str) -> SessionEvent {
    SessionEvent::orchestration(
        "model_selected".to_string(),
        None,
        None,
        Some(serde_json::json!({ "model": model }).to_string()),
        u64::try_from((T0 + secs) * 1000).unwrap(),
    )
}

/// A Codex session with its own OpenAI endpoint and key, launched with
/// `model` (empty when the launch named none).
fn codex_session(id: &str, model: &str) -> Session {
    let mut session = claude_session(id, true);
    session.agent.agent = AgentSoftwareBuild {
        software: AgentSoftware::Codex,
        version: "0.130.0".to_string(),
    };
    session.agent.model = model.to_string();
    session.llm_provider = Some(LlmProviderConfig {
        api_style: LlmApiStyle::OpenAi,
        base_url: "https://api.openai.com".parse().unwrap(),
        api_key: "test-key".to_string(),
        api_key_is_placeholder: true,
        model: None,
    });
    session
}

/// The model a session reports after the server first read it is its model
/// from then on: a direct Claude Code session that named none at launch
/// reports it with `model_selected` on its first assistant message, after the
/// tracker may already have read the session (no model, so no surface). The
/// same event in the history a later hydration replays counts the same way.
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#how-the-rest-server-does-it
#[tokio::test]
async fn test_warmth_store_takes_a_model_the_session_reports_later() {
    let clock = Arc::new(UnwakingClock(StdMutex::new(at(0))));
    let tracker = CacheWarmthTracker::builder().clock(clock.clone()).build();
    let mut updates = tracker.subscribe();

    let mut session = claude_session("s-late-model", true);
    session.agent.model = String::new();
    assert_eq!(
        tracker.session_warmth(&session, || async { Vec::new() }).await,
        None
    );
    clock.set(at(15));
    tracker.observe("s-late-model", &activity(10));
    tracker.settled().await;
    while updates.try_recv().is_ok() {}
    let unidentified = tracker.session_warmth(&session, || async { Vec::new() }).await;
    assert_eq!(
        unidentified.as_ref().and_then(|warmth| warmth.source),
        None,
        "with no model no surface is identified: {unidentified:?}"
    );

    tracker.observe("s-late-model", &model_selected(12, "claude-sonnet-4-5"));
    tracker.settled().await;
    let identified = only_update(&mut updates);
    assert_eq!(
        identified.cache_warmth.source,
        Some(CacheWarmthSource::Activity)
    );
    assert_eq!(
        identified.cache_warmth.surface.as_deref(),
        Some("claude-code-short")
    );
    assert_eq!(identified.cache_warmth.state, CacheWarmthState::Warm);
    assert_eq!(identified.cache_warmth.deadline, Some(at(10 + 300 - 60)));

    // A tracker that hydrates the session afterwards finds the model in its
    // history, whatever order the history holds it in.
    let hydrated = CacheWarmthTracker::builder().clock(clock).build();
    let history = vec![activity(10), model_selected(12, "claude-sonnet-4-5")];
    let warmth = hydrated.session_warmth(&session, || async { history }).await;
    assert_eq!(
        warmth.as_ref().and_then(|warmth| warmth.surface.as_deref()),
        Some("claude-code-short"),
        "{warmth:?}"
    );
}

/// A switch of model changes the session's model: the turn after it is
/// estimated on the new model's surface, and a switch while the session
/// waits makes the cache it left cold (§ Invalidation), since the next turn
/// cannot read a prefix another model stored. An ACP agent acknowledges a
/// selection when it is made, so its switch can arrive while the session
/// waits; a native Claude Code session's is read from its next turn.
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#invalidation
#[tokio::test]
async fn test_warmth_store_follows_a_model_switch() {
    let clock = Arc::new(UnwakingClock(StdMutex::new(at(0))));
    let tracker = CacheWarmthTracker::builder().clock(clock.clone()).build();
    let mut updates = tracker.subscribe();
    let session = codex_session("s-switch", "gpt-4o");
    assert_eq!(
        tracker.session_warmth(&session, || async { Vec::new() }).await,
        None
    );

    // The launch model: OpenAI's in-memory retention, five minutes.
    clock.set(at(15));
    tracker.observe("s-switch", &activity(10));
    tracker.settled().await;
    let launched = only_update(&mut updates);
    assert_eq!(
        launched.cache_warmth.surface.as_deref(),
        Some("openai-in-memory")
    );
    assert_eq!(launched.cache_warmth.state, CacheWarmthState::Warm);

    // Switched while the session waits: the cache it left is cold.
    clock.set(at(25));
    tracker.observe("s-switch", &model_selected(20, "gpt-5.6"));
    tracker.settled().await;
    let switched = only_update(&mut updates);
    assert_eq!(switched.cache_warmth.state, CacheWarmthState::Cold);

    // The next turn runs on the new model, whose surface keeps 30 minutes.
    clock.set(at(35));
    tracker.observe("s-switch", &activity(30));
    tracker.settled().await;
    let next_turn = only_update(&mut updates);
    assert_eq!(
        next_turn.cache_warmth.surface.as_deref(),
        Some("openai-api-current")
    );
    assert_eq!(next_turn.cache_warmth.state, CacheWarmthState::Warm);
    assert_eq!(next_turn.cache_warmth.ttl_secs, Some(1800));

    // A selection of the model already in use changes nothing.
    tracker.observe("s-switch", &model_selected(32, "gpt-5.6"));
    tracker.settled().await;
    no_update(&mut updates);
}

/// What a selection is: a stand-in (`default`) is no model; a selection at
/// the very instant of the last activity is the model that activity ran; the
/// same model spelled with its date snapshot, or an OpenAI model re-selected
/// at another reasoning effort, is no switch, on captured traffic as on
/// activity alone; and a history replays its selections in any order.
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#invalidation
#[tokio::test]
async fn test_warmth_store_reads_a_selection_as_the_model_it_names() {
    let clock = Arc::new(UnwakingClock(StdMutex::new(at(60))));
    let tracker = CacheWarmthTracker::builder().clock(clock.clone()).build();
    let warmth = |session: Session, history: Vec<SessionEvent>| {
        let tracker = CacheWarmthTracker::builder().clock(clock.clone()).build();
        async move { tracker.session_warmth(&session, || async { history }).await }
    };

    // `default` names no model: with nothing else, no surface.
    let mut unnamed = claude_session("s-default", true);
    unnamed.agent.model = "default".to_string();
    let none = warmth(
        unnamed.clone(),
        vec![activity(10), model_selected(5, "default")],
    )
    .await;
    assert_eq!(none.as_ref().and_then(|w| w.source), None, "{none:?}");

    // A selection at the instant of the activity is that activity's model,
    // out of order in the history and replayed twice.
    let history = vec![
        activity(10),
        model_selected(10, "gpt-5.6"),
        model_selected(0, "gpt-4o"),
        model_selected(10, "gpt-5.6"),
    ];
    let same_instant = warmth(codex_session("s-instant", "gpt-4o"), history).await;
    assert_eq!(
        same_instant.as_ref().and_then(|w| w.surface.as_deref()),
        Some("openai-api-current"),
        "{same_instant:?}"
    );
    assert_eq!(
        same_instant.as_ref().map(|w| w.state),
        Some(CacheWarmthState::Warm)
    );

    // Another effort of the same model, after the anchor: still warm.
    let effort = warmth(
        codex_session("s-effort", "gpt-5.6/high"),
        vec![activity(10), model_selected(20, "gpt-5.6/low")],
    )
    .await;
    assert_eq!(
        effort.as_ref().map(|w| (w.surface.as_deref(), w.state)),
        Some((Some("openai-api-current"), CacheWarmthState::Warm)),
        "{effort:?}"
    );

    // Captured traffic: Claude Code reports the model its request already
    // ran, dated, after the request started. Still the request's cache.
    let auth = Arc::new(FixedAuthModes(HashMap::from([(
        "claude:sub".to_string(),
        AuthMode::Subscription,
    )])));
    let captured = CacheWarmthTracker::builder().clock(clock.clone()).auth_modes(auth).build();
    let session = claude_session("s-captured", false);
    captured.session_warmth(&session, || async { Vec::new() }).await;
    // Live, so the account's auth mode (resolved asynchronously) is in.
    captured.observe("s-captured", &llm_request(0, false, Some("sub")));
    captured.observe(
        "s-captured",
        &model_selected(3, "claude-sonnet-4-5-20250929"),
    );
    captured.settled().await;
    let reported = captured.session_warmth(&session, || async { Vec::new() }).await;
    assert_eq!(
        reported.as_ref().map(|w| (w.source, w.state)),
        Some((Some(CacheWarmthSource::Capture), CacheWarmthState::Warm)),
        "{reported:?}"
    );

    // A live selection is processed: another model after the anchor is cold.
    let mut updates = tracker.subscribe();
    let session = codex_session("s-live", "gpt-4o");
    tracker.session_warmth(&session, || async { vec![activity(10)] }).await;
    tracker.settled().await;
    while updates.try_recv().is_ok() {}
    tracker.observe("s-live", &model_selected(30, "gpt-4o/high"));
    tracker.settled().await;
    no_update(&mut updates);
    tracker.observe("s-live", &model_selected(40, "gpt-5.6"));
    tracker.settled().await;
    assert_eq!(
        only_update(&mut updates).cache_warmth.state,
        CacheWarmthState::Cold
    );
}

/// A history source whose loads wait until the test opens its gate, and
/// which counts how many it serves and how many run at once: the stand-in
/// for a session store whose histories take seconds to read.
struct GatedHistory {
    gate: tokio::sync::Semaphore,
    sessions: HashMap<String, Session>,
    /// The sessions whose history has been asked for, in order.
    asked: StdMutex<Vec<String>>,
    history: Vec<SessionEvent>,
    loads: std::sync::atomic::AtomicUsize,
    running: std::sync::atomic::AtomicUsize,
    most_at_once: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl SessionHistorySource for GatedHistory {
    async fn session(&self, session_id: &str) -> Option<Session> {
        self.sessions.get(session_id).cloned()
    }

    async fn history(&self, session_id: &str) -> Vec<SessionEvent> {
        use std::sync::atomic::Ordering::SeqCst;
        self.asked.lock().unwrap().push(session_id.to_string());
        self.loads.fetch_add(1, SeqCst);
        let now = self.running.fetch_add(1, SeqCst) + 1;
        self.most_at_once.fetch_max(now, SeqCst);
        // Each load waits for one permit, which it gives back.
        drop(self.gate.acquire().await.expect("the gate stays open"));
        self.running.fetch_sub(1, SeqCst);
        self.history.clone()
    }
}

/// A session list does not wait for the histories the tracker has not read
/// (`specs/Inbox-Prioritization.md` § Where it lives): `attach_held` answers
/// at once, listing those sessions without an estimate, and rebuilds them in
/// the background a few at a time, each once however often it is listed;
/// the next list carries their estimates.
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#where-it-lives
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_a_list_never_waits_for_a_history_and_rebuilds_a_few_at_a_time() {
    use std::sync::atomic::Ordering::SeqCst;
    let clock = Arc::new(UnwakingClock(StdMutex::new(at(30))));
    let tracker = CacheWarmthTracker::builder()
        .clock(clock)
        .auth_modes(Arc::new(FixedAuthModes(HashMap::from([(
            "claude:sub".to_string(),
            AuthMode::Subscription,
        )]))))
        .build();
    let mut listed: Vec<Session> =
        (0..6).map(|n| claude_session(&format!("s-listed-{n}"), false)).collect();
    let source = Arc::new(GatedHistory {
        gate: tokio::sync::Semaphore::new(0),
        sessions: listed.iter().map(|s| (s.id.clone(), s.clone())).collect(),
        history: vec![llm_request(0, false, Some("sub"))],
        asked: Default::default(),
        loads: Default::default(),
        running: Default::default(),
        most_at_once: Default::default(),
    });
    tracker.set_history_source(source.clone());

    // A request for the whole table queues nothing.
    tracker.attach_held(&mut listed, false);
    tracker.settled().await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(
        source.loads.load(SeqCst),
        0,
        "a full-table list rebuilds nothing"
    );

    // `attach_held` is synchronous, so it cannot wait on a history (the
    // gate is shut); it lists the page without estimates.
    tracker.attach_held(&mut listed, true);
    assert!(listed.iter().all(|s| s.activity.cache_warmth.is_none()));
    // Listing the same page again while they load starts no second load.
    tracker.attach_held(&mut listed, true);

    // The background loads start, at most the list's share at once.
    for _ in 0..500 {
        if source.running.load(SeqCst) >= LISTED_HYDRATIONS_AT_ONCE {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(source.running.load(SeqCst), LISTED_HYDRATIONS_AT_ONCE);

    // Open the gate: every session is rebuilt, once.
    source.gate.add_permits(listed.len());
    for _ in 0..500 {
        if listed.iter().all(|s| tracker.estimate(&s.id).is_some()) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    tracker.settled().await;
    assert_eq!(
        source.loads.load(SeqCst),
        listed.len(),
        "one load per session"
    );
    assert!(source.most_at_once.load(SeqCst) <= LISTED_HYDRATIONS_AT_ONCE);

    // The next list carries every estimate, again without any load.
    tracker.attach_held(&mut listed, true);
    for session in &listed {
        let warmth = session.activity.cache_warmth.as_ref().expect("an estimate");
        assert_eq!(warmth.state, CacheWarmthState::Warm, "{}", session.id);
        assert_eq!(warmth.anchor, Some(at(0)), "{}", session.id);
    }
    assert_eq!(source.loads.load(SeqCst), listed.len());
}

/// A live event of a session a list queued takes its rebuild over, and the
/// list's queued rebuild then skips it: the session's history is read once.
/// Since production 0.6.18 HF-hydrate-bound every hydration, a live event's
/// included, takes one of the same permits, so with all of them held here
/// the live event's rebuild WAITS (no further history is read) instead of
/// reading at once outside the bound, as it did before: an existing test
/// changed to the new contract, not weakened (hub-perf-lead). Once a permit
/// frees, the waiting rebuild reads within a second (no starvation).
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#where-it-lives
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_a_live_event_takes_over_a_rebuild_a_list_queued() {
    use std::sync::atomic::Ordering::SeqCst;
    let clock = Arc::new(UnwakingClock(StdMutex::new(at(30))));
    let tracker = CacheWarmthTracker::builder()
        .clock(clock)
        .auth_modes(Arc::new(FixedAuthModes(HashMap::from([(
            "claude:sub".to_string(),
            AuthMode::Subscription,
        )]))))
        .build();
    let mut listed: Vec<Session> = (0..LISTED_HYDRATIONS_AT_ONCE + 1)
        .map(|n| claude_session(&format!("s-queued-{n}"), false))
        .collect();
    let source = Arc::new(GatedHistory {
        gate: tokio::sync::Semaphore::new(0),
        sessions: listed.iter().map(|s| (s.id.clone(), s.clone())).collect(),
        history: vec![llm_request(0, false, Some("sub"))],
        asked: Default::default(),
        loads: Default::default(),
        running: Default::default(),
        most_at_once: Default::default(),
    });
    tracker.set_history_source(source.clone());
    tracker.attach_held(&mut listed, true);
    for _ in 0..500 {
        if source.running.load(SeqCst) >= LISTED_HYDRATIONS_AT_ONCE {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    // Every permit is held by a load the shut gate stops; one session waits
    // in the queue. Its live event rebuilds it now.
    let asked = source.asked.lock().unwrap().clone();
    let last = listed
        .iter()
        .map(|s| s.id.clone())
        .find(|id| !asked.contains(id))
        .expect("a session still queued");
    tracker.observe(&last, &llm_request(20, true, Some("sub")));
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(
        source.running.load(SeqCst),
        HYDRATIONS_AT_ONCE,
        "the live event's rebuild waits for a permit like every hydration (HF-hydrate-bound)"
    );
    assert!(
        !source.asked.lock().unwrap().contains(&last),
        "not read while it waits"
    );
    // One permit frees: the waiting live rebuild reads within a second.
    source.gate.add_permits(1);
    let freed = std::time::Instant::now();
    while !source.asked.lock().unwrap().contains(&last) {
        assert!(
            freed.elapsed() < std::time::Duration::from_secs(1),
            "the waiting live rebuild reads within 1 s of a permit freeing"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    source.gate.add_permits(listed.len() + 1);
    for _ in 0..500 {
        if listed.iter().all(|s| tracker.estimate(&s.id).is_some()) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    tracker.settled().await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    tracker.settled().await;
    assert!(listed.iter().all(|s| tracker.estimate(&s.id).is_some()));
    assert_eq!(
        source.loads.load(SeqCst),
        listed.len(),
        "one history read per session"
    );
}

/// AH-MEM-CAP (bare-001, 2026-11-25): while one caller reads a session's
/// history for its estimate, another caller reads none and answers at once.
/// Before, each caller that found the session not hydrated read the whole
/// history itself, and for a 913 MB recording the decodes ran side by side.
#[tokio::test]
async fn a_second_caller_reads_no_history_while_one_is_read() {
    let tracker = Arc::new(CacheWarmthTracker::builder().build());
    let session = claude_session("s-big", false);
    let loads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (release, gate) = tokio::sync::oneshot::channel::<()>();
    let first = {
        let tracker = tracker.clone();
        let session = session.clone();
        let loads = loads.clone();
        tokio::spawn(async move {
            tracker
                .session_warmth(&session, || async move {
                    loads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let _ = gate.await;
                    vec![llm_request(0, false, None)]
                })
                .await
        })
    };
    while loads.load(std::sync::atomic::Ordering::SeqCst) == 0 {
        tokio::task::yield_now().await;
    }
    let second = tracker
        .session_warmth(&session, || async {
            loads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Vec::new()
        })
        .await;
    assert_eq!(
        second, None,
        "a caller during the read answers without an estimate"
    );
    assert_eq!(
        loads.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "one history read"
    );
    let _ = release.send(());
    first.await.unwrap();
    // Hydrated now: later callers read nothing either.
    let _ = tracker
        .session_warmth(&session, || async {
            loads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Vec::new()
        })
        .await;
    assert_eq!(loads.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// A caller that goes away while it reads the history leaves the session to
/// the next caller, which reads it.
#[tokio::test]
async fn a_dropped_reader_leaves_the_session_to_the_next_caller() {
    let tracker = Arc::new(CacheWarmthTracker::builder().build());
    let session = claude_session("s-dropped", false);
    let started = Arc::new(tokio::sync::Notify::new());
    let reader = {
        let tracker = tracker.clone();
        let session = session.clone();
        let started = started.clone();
        tokio::spawn(async move {
            tracker
                .session_warmth(&session, || async move {
                    started.notify_one();
                    std::future::pending::<Vec<SessionEvent>>().await
                })
                .await
        })
    };
    started.notified().await;
    reader.abort();
    let _ = reader.await;
    let read = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = read.clone();
    let _ = tracker
        .session_warmth(&session, || async move {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            Vec::new()
        })
        .await;
    assert!(
        read.load(std::sync::atomic::Ordering::SeqCst),
        "the next caller reads the history"
    );
}

/// Production 0.6.18 HF-warmth: after a restart (a tracker that has built
/// nothing), a list of sessions that ended more than the longest
/// prompt-cache lifetime ago ([`cold_after`], 1 h) reads none of their
/// histories: each is answered cold without a read and not tracked at all
/// (HF-warmth2: its row says so again on the next list), so a second list
/// reads nothing either. An open session on the same page is
/// still built from its history, once. Over a real store
/// ([`CacheWarmthTracker::watch_store`]): each whole-history read is counted
/// per session (`history_loads_of`).
///
/// Revert check: with no session cold by age (`cold_by_age` always
/// `false`), every listed session's history is read once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_listing_sessions_ended_over_an_hour_ago_reads_no_history() {
    use crate::handlers::sessions::history_loads_of;
    const ENDED: usize = 12;
    let db = Arc::new(ah_local_db::Database::open_in_memory().await.expect("a database"));
    let store: Arc<dyn SessionStore> =
        Arc::new(crate::models::DatabaseSessionStore::new(Arc::clone(&db)));
    let tracker = CacheWarmthTracker::builder().build();
    tracker.watch_store(&store);
    let now = Utc::now();
    let mut listed: Vec<Session> = (0..ENDED)
        .map(|n| {
            let mut session = claude_session(&format!("hf-warmth-ended-{n}"), false);
            session.status = SessionStatus::Completed;
            session.started_at = Some(now - ChronoDuration::hours(3));
            session.ended_at =
                Some(now - ChronoDuration::minutes(61 + 10 * i64::try_from(n).expect("n")));
            session.updated_at = session.ended_at.expect("ended");
            session
        })
        .collect();
    let mut live = claude_session("hf-warmth-live", false);
    live.started_at = Some(now - ChronoDuration::hours(3));
    live.ended_at = None;
    listed.push(live);
    let cold_before = tracker.cold_installs();

    tracker.attach_held(&mut listed, true);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while tracker.hydrated_warmth("hf-warmth-live").is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "the open session is built"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    tracker.settled().await;

    let loads = |listed: &[Session]| {
        listed
            .iter()
            .map(|s| (s.id.clone(), history_loads_of(&s.id)))
            .collect::<Vec<_>>()
    };
    let after_first = loads(&listed);
    for (id, count) in &after_first[..ENDED] {
        assert_eq!(
            *count, 0,
            "{id}: ended over an hour ago, its history is not read"
        );
        assert!(tracker.hydrated_warmth(id).is_none(), "{id}: not tracked");
    }
    assert_eq!(
        after_first[ENDED],
        ("hf-warmth-live".to_string(), 1),
        "an open session is still built from its history"
    );
    assert_eq!(
        tracker.cold_installs() - cold_before,
        u64::try_from(ENDED).expect("ENDED"),
        "installed cold"
    );

    // Built for good: the next list queues nothing and reads nothing.
    tracker.attach_held(&mut listed, true);
    tracker.settled().await;
    assert_eq!(
        loads(&listed),
        after_first,
        "a second list reads no history"
    );
}

/// Give `session_id` a wait row WRITTEN at `written` (its `updated_at`: a
/// backfill or a lazy derive writes it now), whose state started at
/// `state_since` and whose wait started at `entered_at` (its event times;
/// a fixture row, its other columns minimal).
async fn wait_row(
    db: &ah_local_db::Database,
    session_id: &str,
    written: DateTime<Utc>,
    state_since: Option<DateTime<Utc>>,
    entered_at: Option<DateTime<Utc>>,
) {
    let rfc3339 = |at: DateTime<Utc>| at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    sqlx::query(
        "INSERT INTO session_wait_state \
         (session_id, fold, fold_version, origin, state_since, entered_at, updated_at) \
         VALUES (?, '{}', 1, 'fixture', ?, ?, ?)",
    )
    .bind(session_id)
    .bind(state_since.map(|at| at.timestamp_millis()))
    .bind(entered_at.map(rfc3339))
    .bind(rfc3339(written))
    .execute(db.pool())
    .await
    .expect("a wait row");
}

/// Give `session_id` a recording summary modified at `at` (a fixture row).
async fn recording_row_at(db: &ah_local_db::Database, session_id: &str, at: DateTime<Utc>) {
    sqlx::query(
        "INSERT INTO recording_summaries (session_id, org_id, fold_version, file_identity, \
         head_bytes, boundary_bytes, folded_offset, recording_len, recording_modified_ms, \
         agent_event_count, fold_state, updated_at) \
         VALUES (?, 'org', 1, 'fixture', x'', x'', 0, 0, ?, 0, '{}', ?)",
    )
    .bind(session_id)
    .bind(at.timestamp_millis())
    .bind(at.to_rfc3339())
    .execute(db.pool())
    .await
    .expect("a recording row");
}

/// Production 0.6.18 HF-cold-open: an OPEN session (no `ended_at`; on
/// production about 1,010 `interrupted` and 178 `stopped` rows, most long
/// dead) idle for longer than [`cold_after`] (1 h) is installed cold, its
/// history not read, whatever its status. Its last activity is the latest of
/// its record's `updated_at`, its wait's event times (its state's start and
/// its wait's start) and its recording's modification time, read from the
/// database ([`DatabaseSessionActivity`]). Each of those alone keeps a session
/// active within the hour warm: it is still built from its history. A detail
/// read of a stale open session reads no history either.
///
/// HF-cold-open2: the wait row's WRITE time (`updated_at`) is not activity.
/// On Build C the wait-state backfill and the lazy derive wrote idle
/// sessions' rows at list time, so each looked active and was read whole
/// (`cache_warmth` loads kept rising, ~60 per 5 min). The stale sessions
/// here have rows written just now.
///
/// Revert checks: [`open_cold_by_age`] always `false` (the ended-only rule),
/// or the wait's `updated_at` read as its activity (HF-cold-open as first
/// built): the stale sessions are read, and their assertions fail.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_listing_open_sessions_idle_over_an_hour_reads_no_history() {
    use crate::handlers::sessions::history_loads_of;
    let db = Arc::new(ah_local_db::Database::open_in_memory().await.expect("a database"));
    let store: Arc<dyn SessionStore> =
        Arc::new(crate::models::DatabaseSessionStore::new(Arc::clone(&db)));
    let tracker = CacheWarmthTracker::builder()
        .session_activity(Arc::new(DatabaseSessionActivity::new(Arc::clone(&db))))
        .build();
    tracker.watch_store(&store);
    let now = Utc::now();
    let ago = |minutes: i64| now - ChronoDuration::minutes(minutes);
    let open = |id: &str, status: SessionStatus, updated: DateTime<Utc>| {
        let mut session = claude_session(id, false);
        session.status = status;
        session.started_at = Some(ago(600));
        session.ended_at = None;
        session.updated_at = updated;
        session
    };

    // Stale: every activity over an hour old, or absent. Two have wait rows
    // a backfill derived just now (written now, HF-cold-open2).
    let stale_interrupted = open(
        "hf-co-stale-interrupted",
        SessionStatus::Interrupted,
        ago(180),
    );
    wait_row(&db, &stale_interrupted.id, ago(0), None, None).await;
    recording_row_at(&db, &stale_interrupted.id, ago(90)).await;
    let stale_running = open("hf-co-stale-running", SessionStatus::Running, ago(180));
    wait_row(&db, &stale_running.id, ago(0), Some(ago(75)), Some(ago(80))).await;
    let stale_stopped = open("hf-co-stale-stopped", SessionStatus::Stopped, ago(180));
    // Active within the hour by one source each.
    let fresh_state = open("hf-co-fresh-state", SessionStatus::Running, ago(180));
    wait_row(&db, &fresh_state.id, ago(120), Some(ago(5)), None).await;
    let fresh_wait = open("hf-co-fresh-wait", SessionStatus::Running, ago(180));
    wait_row(&db, &fresh_wait.id, ago(120), Some(ago(200)), Some(ago(5))).await;
    let fresh_recording = open(
        "hf-co-fresh-recording",
        SessionStatus::Interrupted,
        ago(180),
    );
    wait_row(&db, &fresh_recording.id, ago(0), None, None).await;
    recording_row_at(&db, &fresh_recording.id, ago(5)).await;
    let fresh_record = open("hf-co-fresh-record", SessionStatus::Running, ago(10));

    let stale = [stale_interrupted, stale_running, stale_stopped];
    let fresh = [fresh_state, fresh_wait, fresh_recording, fresh_record];
    let mut listed: Vec<Session> = stale.iter().chain(fresh.iter()).cloned().collect();
    let cold_before = tracker.cold_installs();

    tracker.attach_held(&mut listed, true);
    eventually("every listed session is built", || {
        listed.iter().all(|session| tracker.hydrated_warmth(&session.id).is_some())
    })
    .await;
    tracker.settled().await;

    for session in &stale {
        assert_eq!(
            history_loads_of(&session.id),
            0,
            "{}: open, idle over an hour, its history is not read",
            session.id
        );
    }
    for session in &fresh {
        assert_eq!(
            history_loads_of(&session.id),
            1,
            "{}: active within the hour, still built from its history",
            session.id
        );
    }
    assert_eq!(tracker.cold_installs() - cold_before, 3, "installed cold");

    // Built for good: a second list reads nothing.
    tracker.attach_held(&mut listed, true);
    tracker.settled().await;
    for session in stale.iter().chain(fresh.iter()) {
        assert!(
            history_loads_of(&session.id) <= 1,
            "{}: read at most once",
            session.id
        );
    }

    // A detail read of a stale open session the tracker has not seen reads
    // no history either.
    let detail = open("hf-co-stale-detail", SessionStatus::Interrupted, ago(180));
    wait_row(&db, &detail.id, ago(0), Some(ago(100)), None).await;
    let read = std::sync::atomic::AtomicBool::new(false);
    let _ = tracker
        .session_warmth(&detail, || async {
            read.store(true, std::sync::atomic::Ordering::SeqCst);
            Vec::new()
        })
        .await;
    assert!(
        !read.load(std::sync::atomic::Ordering::SeqCst),
        "a detail read of a stale open session reads no history"
    );
}

/// A gated source over `ids`, each a running session, whose every history
/// is `history`; the gate starts closed.
fn gated_over(ids: &[&str], history: Vec<SessionEvent>) -> Arc<GatedHistory> {
    Arc::new(GatedHistory {
        gate: tokio::sync::Semaphore::new(0),
        sessions: ids
            .iter()
            .map(|id| {
                let mut session = claude_session(id, false);
                session.status = SessionStatus::Running;
                session.ended_at = None;
                session.updated_at = Utc::now();
                (id.to_string(), session)
            })
            .collect(),
        asked: StdMutex::new(Vec::new()),
        history,
        loads: std::sync::atomic::AtomicUsize::new(0),
        running: std::sync::atomic::AtomicUsize::new(0),
        most_at_once: std::sync::atomic::AtomicUsize::new(0),
    })
}

/// Production 0.6.18 HF-hydrate-bound: every hydration's history read
/// counts against one bound ([`HYDRATIONS_AT_ONCE`], the lists' 2): a live
/// event's (`observe` of a session not tracked yet), the inbox's
/// (`warmth_or_queue_hydration`), a detail read's (`session_warmth`) and a
/// list's. Only the lists' were bounded, so on Build F a few giant active
/// sessions' histories were decoded side by side (RSS 1.4 -> 4.7 GB).
///
/// Revert check: no permit outside the list path (the lists' bound only):
/// the live, inbox and detail reads run together and the most at once
/// exceeds the bound.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_every_hydration_shares_one_bound() {
    use std::sync::atomic::Ordering::SeqCst;
    let ids = [
        "hb-live-1",
        "hb-live-2",
        "hb-live-3",
        "hb-inbox-1",
        "hb-inbox-2",
        "hb-detail-1",
        "hb-detail-2",
        "hb-list-1",
        "hb-list-2",
    ];
    let source = gated_over(&ids, vec![activity(10)]);
    let tracker = CacheWarmthTracker::builder().build();
    tracker.set_history_source(Arc::clone(&source) as Arc<dyn SessionHistorySource>);

    for id in &ids[0..3] {
        tracker.observe(id, &activity(20));
    }
    for id in &ids[3..5] {
        assert!(tracker.warmth_or_queue_hydration(id).is_none());
    }
    let details = ids[5..7]
        .iter()
        .map(|id| {
            let tracker = tracker.clone();
            let source = Arc::clone(&source);
            let session = source.sessions[*id].clone();
            tokio::spawn(async move {
                let id = session.id.clone();
                tracker
                    .session_warmth(&session, || async move { source.history(&id).await })
                    .await
            })
        })
        .collect::<Vec<_>>();
    let mut listed: Vec<Session> =
        ids[7..9].iter().map(|id| source.sessions[*id].clone()).collect();
    tracker.attach_held(&mut listed, true);

    // Every trigger has had time to start its read: the bound is reached and
    // the rest wait for a permit.
    eventually("the bound's reads start", || {
        source.running.load(SeqCst) >= HYDRATIONS_AT_ONCE
    })
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(
        source.running.load(SeqCst),
        HYDRATIONS_AT_ONCE,
        "no more than the bound read at once while the gate is closed"
    );

    source.gate.add_permits(ids.len() * 4);
    for detail in details {
        let _ = detail.await.expect("the detail read");
    }
    tracker.settled().await;
    assert!(
        source.most_at_once.load(SeqCst) <= HYDRATIONS_AT_ONCE,
        "at most {HYDRATIONS_AT_ONCE} histories read at once, saw {}",
        source.most_at_once.load(SeqCst)
    );
    assert_eq!(
        source.loads.load(SeqCst),
        ids.len(),
        "each session read once"
    );
}

/// Recording sizes by session: the hydration bounds' choice
/// ([`SessionActivitySource::history_bytes`]); no activity time.
struct FixedSizes(HashMap<String, u64>);

#[async_trait]
impl SessionActivitySource for FixedSizes {
    async fn last_activity(&self, _session_id: &str) -> Option<DateTime<Utc>> {
        None
    }

    async fn history_bytes(&self, session_id: &str) -> Option<u64> {
        self.0.get(session_id).copied()
    }
}

/// A source whose giant sessions' reads wait on their own gate (a multi-GB
/// read that takes minutes) while the small ones' return at once, counting
/// what runs.
struct SplitHistory {
    sessions: HashMap<String, Session>,
    giants: HashSet<String>,
    giant_gate: tokio::sync::Semaphore,
    giant_running: std::sync::atomic::AtomicUsize,
    giant_loads: std::sync::atomic::AtomicUsize,
    small_loads: std::sync::atomic::AtomicUsize,
    running: std::sync::atomic::AtomicUsize,
    most_at_once: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl SessionHistorySource for SplitHistory {
    async fn session(&self, session_id: &str) -> Option<Session> {
        self.sessions.get(session_id).cloned()
    }

    async fn history(&self, session_id: &str) -> Vec<SessionEvent> {
        use std::sync::atomic::Ordering::SeqCst;
        let now = self.running.fetch_add(1, SeqCst) + 1;
        self.most_at_once.fetch_max(now, SeqCst);
        if self.giants.contains(session_id) {
            self.giant_running.fetch_add(1, SeqCst);
            self.giant_loads.fetch_add(1, SeqCst);
            drop(self.giant_gate.acquire().await.expect("the giant gate stays open"));
            self.giant_running.fetch_sub(1, SeqCst);
        } else {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            self.small_loads.fetch_add(1, SeqCst);
        }
        self.running.fetch_sub(1, SeqCst);
        vec![activity(10)]
    }
}

/// Production 0.6.18 HF-hydrate-bound, the head-of-line case: a session
/// known to be LARGE (its recording at least the threshold, read before its
/// history) is read under its own bound of one ([`LARGE_HYDRATIONS_AT_ONCE`]),
/// so two giant active sessions never hold the small reads' permits. With one
/// giant read held open and a second waiting, five small hydrations (inbox,
/// detail, list) all complete; at most 3 reads ever run at once.
///
/// Revert check: one shared bound for every size (the two giants take both
/// permits): the small reads wait behind them and do not complete.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_small_hydrations_progress_while_giant_reads_run() {
    use std::sync::atomic::Ordering::SeqCst;
    let giants = ["hb-giant-1", "hb-giant-2"];
    let small = [
        "hb-small-inbox-1",
        "hb-small-inbox-2",
        "hb-small-detail",
        "hb-small-list-1",
        "hb-small-list-2",
    ];
    let session = |id: &str| {
        let mut session = claude_session(id, false);
        session.status = SessionStatus::Running;
        session.ended_at = None;
        session.updated_at = Utc::now();
        (id.to_string(), session)
    };
    let source = Arc::new(SplitHistory {
        sessions: giants.iter().chain(small.iter()).map(|id| session(id)).collect(),
        giants: giants.iter().map(|id| id.to_string()).collect(),
        giant_gate: tokio::sync::Semaphore::new(0),
        giant_running: std::sync::atomic::AtomicUsize::new(0),
        giant_loads: std::sync::atomic::AtomicUsize::new(0),
        small_loads: std::sync::atomic::AtomicUsize::new(0),
        running: std::sync::atomic::AtomicUsize::new(0),
        most_at_once: std::sync::atomic::AtomicUsize::new(0),
    });
    let sizes = giants.iter().map(|id| (id.to_string(), 10_000_000_000_u64)).collect();
    let tracker = CacheWarmthTracker::builder()
        .session_activity(Arc::new(FixedSizes(sizes)))
        .large_history_bytes(1_000_000)
        .build();
    tracker.set_history_source(Arc::clone(&source) as Arc<dyn SessionHistorySource>);

    // Two giant active sessions start reading first (their live events).
    for id in giants {
        tracker.observe(id, &activity(20));
    }
    // At least one (exactly one is asserted below, once the small reads ran):
    // under a shared bound both giants read here, and the test must fail on
    // the small reads, not on this wait (the revert check's message).
    eventually("a giant read starts", || {
        source.giant_running.load(SeqCst) >= 1
    })
    .await;

    // Then five small hydrations, of every kind.
    for id in &small[0..2] {
        assert!(tracker.warmth_or_queue_hydration(id).is_none());
    }
    let detail = {
        let tracker = tracker.clone();
        let source = Arc::clone(&source);
        let session = source.sessions[small[2]].clone();
        tokio::spawn(async move {
            let id = session.id.clone();
            tracker
                .session_warmth(&session, || async move { source.history(&id).await })
                .await
        })
    };
    let mut listed: Vec<Session> =
        small[3..5].iter().map(|id| source.sessions[*id].clone()).collect();
    tracker.attach_held(&mut listed, true);

    eventually(
        "the five small reads complete while a giant read is open",
        || source.small_loads.load(SeqCst) == small.len(),
    )
    .await;
    assert_eq!(
        source.giant_running.load(SeqCst),
        1,
        "one giant read at a time"
    );
    assert_eq!(
        source.giant_loads.load(SeqCst),
        1,
        "the second giant waits for the first"
    );
    let _ = detail.await.expect("the detail read");

    source.giant_gate.add_permits(8);
    tracker.settled().await;
    assert_eq!(
        source.giant_loads.load(SeqCst),
        giants.len(),
        "each giant read once"
    );
    assert!(
        source.most_at_once.load(SeqCst) <= HYDRATIONS_AT_ONCE + LARGE_HYDRATIONS_AT_ONCE,
        "at most {} reads at once, saw {}",
        HYDRATIONS_AT_ONCE + LARGE_HYDRATIONS_AT_ONCE,
        source.most_at_once.load(SeqCst)
    );
}

/// A gap-sample store whose first read blocks until the test opens its gate:
/// the tracker's worker then waits inside an install (its org samples' load).
#[derive(Debug)]
struct GatedSamples {
    gate: tokio::sync::Semaphore,
    waiting: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl GapSampleStore for GatedSamples {
    async fn record(
        &self,
        _org_id: &str,
        _sample: &ah_local_db::CacheGapSampleRow,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    async fn recent(
        &self,
        _org_id: &str,
        _limit: usize,
    ) -> anyhow::Result<Vec<ah_local_db::CacheGapSampleRow>> {
        self.waiting.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        drop(self.gate.acquire().await.expect("the gate stays open"));
        self.waiting.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        Ok(Vec::new())
    }
}

/// Production 0.6.18 HF-hydrate-bound (v4): the trim counts the events of
/// MANY installs since the last trim, not one install's: Build F's heap
/// ratcheted on loads of ~5,400 events each, which a per-install threshold of
/// 100,000 never reached. Three 40-event installs over a 100-event threshold
/// trim once, after the third; within the cooldown, three more do not trim
/// again.
///
/// Revert check: the per-install threshold (v3): no 40-event install trims.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_many_mid_size_installs_trim_the_allocator() {
    let ids = [
        "hb-cum-1", "hb-cum-2", "hb-cum-3", "hb-cum-4", "hb-cum-5", "hb-cum-6",
    ];
    let history = (0..40).map(|n| activity(10 + n)).collect::<Vec<_>>();
    let source = gated_over(&ids, history);
    source.gate.add_permits(64);
    let tracker = CacheWarmthTracker::builder()
        .trim_after_events(100)
        .trim_cooldown(std::time::Duration::from_secs(3_600))
        .trim_above_rss(1, Arc::new(|| Some(u64::MAX)))
        .build();
    tracker.set_history_source(Arc::clone(&source) as Arc<dyn SessionHistorySource>);
    for (n, id) in ids[0..2].iter().enumerate() {
        assert!(tracker.warmth_or_queue_hydration(id).is_none());
        tracker.settled().await;
        assert_eq!(
            tracker.allocator_trims(),
            0,
            "{} installs, {} events: no trim yet",
            n + 1,
            40 * (n + 1)
        );
    }
    assert!(tracker.warmth_or_queue_hydration(ids[2]).is_none());
    tracker.settled().await;
    eventually("the third 40-event install (120 in all) trims once", || {
        tracker.allocator_trims() == 1
    })
    .await;
    for id in &ids[3..6] {
        assert!(tracker.warmth_or_queue_hydration(id).is_none());
        tracker.settled().await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(
        tracker.allocator_trims(),
        1,
        "within the cooldown, no second trim"
    );
}

/// Production 0.6.18 HF-hydrate-bound v5, the safety valve: a trim stalls
/// allocation for up to ~1 s (measured 0.68-1.26 s on a fragmented ~2.8 GB
/// heap), so it runs only while the process's resident memory is above the
/// threshold. Below it a due trim is skipped and counted, and the events keep
/// counting; above it the next due install trims.
///
/// Revert check: no resident-memory gate: the third install trims below the
/// threshold.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_the_trim_waits_for_resident_memory_above_its_threshold() {
    use std::sync::atomic::Ordering::SeqCst;
    const GIB: u64 = 1024 * 1024 * 1024;
    let ids = ["hb-rss-1", "hb-rss-2", "hb-rss-3", "hb-rss-4"];
    let history = (0..40).map(|n| activity(10 + n)).collect::<Vec<_>>();
    let source = gated_over(&ids, history);
    source.gate.add_permits(64);
    let resident = Arc::new(std::sync::atomic::AtomicU64::new(GIB));
    let tracker = CacheWarmthTracker::builder()
        .trim_after_events(100)
        .trim_cooldown(std::time::Duration::ZERO)
        .trim_above_rss(5 * GIB, {
            let resident = Arc::clone(&resident);
            Arc::new(move || Some(resident.load(SeqCst)))
        })
        .build();
    tracker.set_history_source(Arc::clone(&source) as Arc<dyn SessionHistorySource>);
    for id in &ids[0..3] {
        assert!(tracker.warmth_or_queue_hydration(id).is_none());
        tracker.settled().await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(
        tracker.allocator_trims(),
        0,
        "below the RSS threshold: no trim"
    );
    assert!(
        tracker.allocator_trims_skipped() >= 1,
        "the due trim was skipped and counted"
    );

    resident.store(6 * GIB, SeqCst);
    assert!(tracker.warmth_or_queue_hydration(ids[3]).is_none());
    tracker.settled().await;
    eventually("above the threshold, the next due install trims", || {
        tracker.allocator_trims() == 1
    })
    .await;
}

/// Production 0.6.18 HF-hydrate-bound A1: a history read keeps its permit
/// until the worker has applied its install, so the whole histories queued
/// behind a slow worker count against the bound. With the worker held inside
/// the first install, only the bound's reads complete (one installing, one
/// queued: the queue gauge shows it); the rest wait to be read. Before, every
/// finished read queued its whole history in the unbounded channel (Build F:
/// RSS +6 GB in 30 min while loads finished at ~11 a minute).
///
/// Revert check: the permit dropped after the read: all six reads complete
/// and queue while the worker is held.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_queued_installs_count_against_the_hydration_bound() {
    use std::sync::atomic::Ordering::SeqCst;
    let ids = ["hb-q-1", "hb-q-2", "hb-q-3", "hb-q-4", "hb-q-5", "hb-q-6"];
    let source = gated_over(&ids, vec![activity(10)]);
    source.gate.add_permits(64);
    let samples = Arc::new(GatedSamples {
        gate: tokio::sync::Semaphore::new(0),
        waiting: std::sync::atomic::AtomicUsize::new(0),
    });
    let tracker = CacheWarmthTracker::builder()
        .gap_samples(Arc::clone(&samples) as Arc<dyn GapSampleStore>)
        .build();
    tracker.set_history_source(Arc::clone(&source) as Arc<dyn SessionHistorySource>);

    for id in ids {
        assert!(tracker.warmth_or_queue_hydration(id).is_none());
    }
    eventually("the worker waits inside the first install", || {
        samples.waiting.load(SeqCst) == 1
    })
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(
        source.loads.load(SeqCst),
        HYDRATIONS_AT_ONCE,
        "only the bound's histories are alive: one installing, one queued"
    );
    assert_eq!(
        tracker.install_queue(),
        (1, 1),
        "the queue gauge: one install, its one event"
    );

    samples.gate.add_permits(64);
    tracker.settled().await;
    assert_eq!(
        source.loads.load(SeqCst),
        ids.len(),
        "each session read once"
    );
    assert_eq!(tracker.install_queue(), (0, 0), "nothing left queued");
}

/// Production 0.6.18 HF-hydrate-bound A2: an event that is not activity (a
/// status, an agent's cache report) for a session the tracker does not hold
/// is decided by the session's record: one cold by age (it ended hours ago)
/// is installed without reading its history, however many such events come.
/// Before, each one read the whole history again (the sweep drops an ended
/// entry once cold, and the next status event rebuilt it).
///
/// Revert check: every live event of an untracked session reads its history.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_status_event_of_an_ended_session_reads_no_history() {
    let now = Utc::now();
    let mut ended = claude_session("hb-ended", false);
    ended.status = SessionStatus::Completed;
    ended.started_at = Some(now - ChronoDuration::hours(5));
    ended.ended_at = Some(now - ChronoDuration::hours(3));
    ended.updated_at = now - ChronoDuration::hours(3);
    let source = Arc::new(CountingHistory {
        sessions: HashMap::from([(ended.id.clone(), ended.clone())]),
        loads: std::sync::atomic::AtomicUsize::new(0),
    });
    let tracker = CacheWarmthTracker::builder().build();
    tracker.set_history_source(Arc::clone(&source) as Arc<dyn SessionHistorySource>);
    let cold_before = tracker.cold_installs();

    for n in 0..3 {
        tracker.observe(
            &ended.id,
            &SessionEvent::status(
                SessionStatus::Completed,
                u64::try_from(now.timestamp_millis()).expect("now") + n,
            ),
        );
        tracker.settled().await;
    }
    assert_eq!(
        source.loads.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "a status event of a session ended hours ago reads no history"
    );
    assert!(tracker.cold_installs() > cold_before, "installed cold");
}

/// Production 0.6.18 HF-hydrate-bound: an install of at least the threshold's
/// history events gives the allocator's free memory back to the system
/// afterwards, off the async worker, counted
/// (`ah_hub_cache_warmth_allocator_trims_total`); a smaller one does not.
///
/// Revert check: no trim after an install: the count stays 0.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_large_install_trims_the_allocator() {
    let history = (0..20).map(|n| activity(10 + n)).collect::<Vec<_>>();

    let large = gated_over(&["hb-trim-large"], history.clone());
    large.gate.add_permits(16);
    let tracker = CacheWarmthTracker::builder()
        .trim_after_events(10)
        .trim_above_rss(1, Arc::new(|| Some(u64::MAX)))
        .build();
    tracker.set_history_source(Arc::clone(&large) as Arc<dyn SessionHistorySource>);
    assert!(tracker.warmth_or_queue_hydration("hb-trim-large").is_none());
    tracker.settled().await;
    eventually(
        "a 20-event install over a 10-event threshold trims once",
        || tracker.allocator_trims() == 1,
    )
    .await;

    let small = gated_over(&["hb-trim-small"], history);
    small.gate.add_permits(16);
    let quiet = CacheWarmthTracker::builder().trim_after_events(1_000).build();
    quiet.set_history_source(Arc::clone(&small) as Arc<dyn SessionHistorySource>);
    assert!(quiet.warmth_or_queue_hydration("hb-trim-small").is_none());
    quiet.settled().await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(
        quiet.allocator_trims(),
        0,
        "a 20-event install under a 1,000-event threshold does not trim"
    );
    assert_eq!(small.loads.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// A history source over fixed records that counts its history reads.
struct CountingHistory {
    sessions: HashMap<String, Session>,
    loads: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl SessionHistorySource for CountingHistory {
    async fn session(&self, session_id: &str) -> Option<Session> {
        self.sessions.get(session_id).cloned()
    }

    async fn history(&self, _session_id: &str) -> Vec<SessionEvent> {
        self.loads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Vec::new()
    }
}

/// A tracker on `clock` whose sessions' account `claude:sub` is a
/// subscription, over `source`.
fn tracker_over(clock: Arc<ManualWarmthClock>, source: Arc<CountingHistory>) -> CacheWarmthTracker {
    let tracker = CacheWarmthTracker::builder()
        .clock(clock)
        .auth_modes(Arc::new(FixedAuthModes(HashMap::from([(
            "claude:sub".to_string(),
            AuthMode::Subscription,
        )]))))
        .build();
    tracker.set_history_source(source);
    tracker
}

/// Build `session_id` from live events: a first request starts its
/// hydration (which reads the history the store holds, here none, so that
/// request itself is not kept), then `count` more, one a second from
/// `from_secs`. The clock is the caller's.
async fn build_with_requests(
    tracker: &CacheWarmthTracker,
    session_id: &str,
    from_secs: i64,
    count: i64,
) {
    tracker.observe(session_id, &llm_request(from_secs, false, Some("sub")));
    tracker.settled().await;
    for n in 1..=count {
        tracker.observe(session_id, &llm_request(from_secs + n, true, Some("sub")));
    }
    tracker.settled().await;
}

/// Wait (at most 30 s) until `done` holds, the tracker's worker running
/// its sweeps meanwhile.
async fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !done() {
        assert!(std::time::Instant::now() < deadline, "{what}");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// Production 0.6.18 HF-warmth2: a session that goes cold by age (no
/// activity for [`cold_after`], 1 h) keeps none of its observations. The
/// tracker's sweep makes an open session a cold tombstone: still built (no
/// read queues its history again), no heap of its own, a fixed size per
/// entry; an ended one it drops (its row says it is cold, HF-warmth). A
/// live event warms a tombstone again from its record and the event, no
/// history read.
///
/// Revert check: no session cold by age (`TrackedSession::cold_at` always
/// `false`): each keeps its 1000 requests.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_session_cold_by_age_keeps_no_observations() {
    use std::sync::atomic::Ordering::SeqCst;
    const OPEN: usize = 3;
    let clock = Arc::new(ManualWarmthClock::new(at(0)));
    let mut records = (0..OPEN)
        .map(|n| claude_session(&format!("hf-warmth2-open-{n}"), false))
        .collect::<Vec<_>>();
    let mut ended = claude_session("hf-warmth2-ended", false);
    ended.status = SessionStatus::Completed;
    ended.ended_at = Some(at(1_000));
    ended.updated_at = at(1_000);
    records.push(ended);
    let source = Arc::new(CountingHistory {
        sessions: records.iter().map(|s| (s.id.clone(), s.clone())).collect(),
        loads: Default::default(),
    });
    let tracker = tracker_over(Arc::clone(&clock), Arc::clone(&source));
    for session in &records {
        build_with_requests(&tracker, &session.id, 0, 1_000).await;
        assert_eq!(
            tracker.tracked_requests(&session.id),
            Some(1_000),
            "{}",
            session.id
        );
    }
    clock.set(at(1_000));
    tracker.settled().await;
    let loads = source.loads.load(SeqCst);
    assert_eq!(loads, records.len(), "one history read each, to build it");

    // Past the hour, and past the next sweep.
    clock.set(at(1_000 + 3_600 + 2 * SWEEP_INTERVAL_SECS));
    eventually("the sweep drops the cold sessions' observations", || {
        tracker.tracked_totals().1 == 0
    })
    .await;
    for session in &records[..OPEN] {
        assert_eq!(
            tracker.tracked_requests(&session.id),
            Some(0),
            "{}",
            session.id
        );
        assert!(
            tracker.is_heap_free_tombstone(&session.id),
            "{}: a heap-free tombstone",
            session.id
        );
        assert_eq!(
            tracker.hydrated_warmth(&session.id),
            Some(None),
            "{}: still built, no estimate",
            session.id
        );
    }
    assert_eq!(
        tracker.tracked_requests("hf-warmth2-ended"),
        None,
        "an ended session's entry is dropped"
    );
    assert_eq!(
        tracker.tracked_totals().0,
        OPEN,
        "the open sessions' tombstones only"
    );
    // A tombstone costs its key and this, whatever its history was.
    assert!(
        CacheWarmthTracker::tombstone_size() <= 2_048,
        "a tombstone is {} bytes",
        CacheWarmthTracker::tombstone_size()
    );
    // Listing them reads nothing.
    let mut listed = records[..OPEN].to_vec();
    tracker.attach_held(&mut listed, true);
    tracker.settled().await;
    assert_eq!(source.loads.load(SeqCst), loads, "no history read again");

    // A live event warms one again: its record and the event, no history.
    let now = 1_000 + 3_600 + 2 * SWEEP_INTERVAL_SECS + 1;
    tracker.observe(&records[0].id, &llm_request(now, false, Some("sub")));
    eventually("a live event warms a tombstone", || {
        tracker.estimate(&records[0].id).is_some()
    })
    .await;
    assert_eq!(tracker.tracked_requests(&records[0].id), Some(1));
    assert_eq!(
        source.loads.load(SeqCst),
        loads,
        "warmed without a history read"
    );
}

/// Production 0.6.18 HF-warmth2: under a long-running workload (two new
/// sessions a minute, 50 requests each, for three hours of the tracker's
/// clock), the requests the tracker holds stay bounded by the sessions
/// active within the last hour (and a sweep), not by every session it ever
/// saw.
///
/// Revert check: no session cold by age: every session's requests are kept,
/// three times the bound.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_the_tracker_stays_bounded_by_the_last_hours_sessions() {
    const MINUTES: i64 = 180;
    const PER_MINUTE: i64 = 2;
    const REQUESTS: i64 = 50;
    let clock = Arc::new(ManualWarmthClock::new(at(0)));
    let ids = (0..MINUTES * PER_MINUTE)
        .map(|n| format!("hf-warmth2-load-{n}"))
        .collect::<Vec<_>>();
    let source = Arc::new(CountingHistory {
        sessions: ids.iter().map(|id| (id.clone(), claude_session(id, false))).collect(),
        loads: Default::default(),
    });
    let tracker = tracker_over(Arc::clone(&clock), source);
    let mut most = 0;
    for minute in 0..MINUTES {
        clock.set(at(minute * 60));
        for k in 0..PER_MINUTE {
            let id = &ids[usize::try_from(minute * PER_MINUTE + k).expect("index")];
            build_with_requests(&tracker, id, minute * 60, REQUESTS).await;
        }
        clock.set(at((minute + 1) * 60));
        tracker.settled().await;
        tokio::task::yield_now().await;
        most = most.max(tracker.tracked_totals().1);
    }
    // The last hour's sessions, plus those of the minutes a sweep may lag.
    let bound = usize::try_from(PER_MINUTE * REQUESTS * (60 + 2 * SWEEP_INTERVAL_SECS / 60 + 2))
        .expect("bound");
    let ever = usize::try_from(MINUTES * PER_MINUTE * REQUESTS).expect("ever");
    eventually("the tracker is bounded by the last hour's sessions", || {
        tracker.tracked_totals().1 <= bound
    })
    .await;
    assert!(
        most <= bound + usize::try_from(PER_MINUTE * REQUESTS).expect("one minute"),
        "at most {most} requests held (bound {bound}, ever {ever})"
    );
}

/// `events` as `session_id`'s recording under `dir`; its path.
fn recording_of(
    dir: &std::path::Path,
    session_id: &str,
    events: &[SessionEvent],
) -> std::path::PathBuf {
    let registry = crate::ahr_events::AhrEventWriterRegistry::new(
        dir.to_path_buf(),
        ah_core::EventStoragePolicy::AhrOnly,
    );
    for batch in events.chunks(1_000) {
        registry.append_events(session_id, batch).expect("append").expect("written");
    }
    registry.flush_session(session_id);
    crate::ahr_events::events_ahr_path(dir, session_id)
}

/// An xAI request (a `learned` surface, so tied pairs give gap samples):
/// a write or a hit, at `secs`.
fn xai_request(secs: i64, read: bool) -> SessionEvent {
    let SessionEvent::LlmRequest(mut request) = llm_request(secs, read, None) else {
        unreachable!()
    };
    request.model = b"grok-4".to_vec();
    Arc::make_mut(request.capture.as_mut().unwrap()).provider_host = Some(b"api.x.ai".to_vec());
    request.usage = Some(Arc::new(TokenUsage {
        source: ah_rest_api_contract::TokenUsageSource::ProxyResponse,
        input_tokens: Some(50_100),
        output_tokens: Some(200),
        input_cached_tokens: Some(if read { 50_000 } else { 0 }),
        ..TokenUsage::default()
    }));
    SessionEvent::LlmRequest(request)
}

fn xai_session(id: &str) -> Session {
    let mut session = claude_session(id, true);
    session.agent.agent.software = AgentSoftware::Grok;
    session.agent.model = "grok-4".to_string();
    if let Some(provider) = session.llm_provider.as_mut() {
        provider.base_url = "https://api.x.ai".parse().unwrap();
        provider.api_style = LlmApiStyle::OpenAi;
    }
    session
}

/// A fresh tracker's estimate of `session` from `history`, and the gap
/// samples it persisted (newest first).
async fn estimate_from(
    session: &Session,
    history: WarmthHistory,
) -> (Option<SessionCacheWarmth>, Vec<(u64, bool)>) {
    let db = Arc::new(ah_local_db::Database::open_in_memory().await.expect("database"));
    let samples = Arc::new(DatabaseGapSamples::new(Arc::clone(&db)));
    let tracker = CacheWarmthTracker::builder()
        .clock(Arc::new(ManualWarmthClock::new(at(2_000))))
        .gap_samples(samples.clone())
        .build();
    let estimate = tracker.session_warmth_reduced(session, || async { history }).await;
    tracker.settled().await;
    // Persisting runs in the background: until two reads agree.
    let mut stored = Vec::new();
    for _ in 0..100 {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let now: Vec<(u64, bool)> = samples
            .recent(ah_local_db::DEFAULT_TENANT_ID, 50)
            .await
            .unwrap()
            .iter()
            .map(|row| (row.gap_secs, row.hit))
            .collect();
        if now == stored && !now.is_empty() {
            break;
        }
        stored = now;
    }
    (estimate, stored)
}

/// HF-warmth-stream: a hydration that reads each source as a stream and
/// keeps only the estimate's inputs folds to the estimate, and persists the
/// gap samples, the whole merged history gives, for a store and a recording
/// out of order with each other and holding the same events (duplicates the
/// merge drops: a duplicate kept would add a zero-gap sample).
#[tokio::test]
async fn the_estimate_from_a_streamed_hydration_equals_the_whole_history_one() {
    let tmp = tempfile::tempdir().unwrap();
    let recorded = vec![
        xai_request(0, false),
        xai_request(60, true),
        activity(30),
        agent_cache_report(100, true, Some(300)),
        SessionEvent::log(
            ah_rest_api_contract::SessionLogLevel::Info,
            "noise".to_string(),
            None,
            u64::try_from((T0 + 40) * 1000).unwrap(),
        ),
        xai_request(1_500, true),
        xai_request(960, false),
    ];
    let path = recording_of(tmp.path(), "s-stream", &recorded);
    let from_recording = crate::ahr_events::reconstruct_session_events(&path).expect("read back");
    // The store holds two of the recording's events as the recording holds
    // them (duplicates), and events of its own, earlier than some recorded.
    let store = vec![
        model_selected(5, "grok-4"),
        from_recording[1].clone(),
        activity(70),
        SessionEvent::status(
            SessionStatus::Running,
            u64::try_from((T0 + 1) * 1000).unwrap(),
        ),
        xai_request(400, true),
        from_recording[6].clone(),
    ];
    let whole =
        crate::handlers::sessions::merge_session_event_sources(store.clone(), from_recording);
    let whole_history = WarmthHistory::of_events(&whole);
    let (inputs, read) = crate::handlers::sessions::merge_reduced_sources_of(
        store.clone(),
        Some(&path),
        "s-stream",
        warmth_input,
    );
    assert_eq!(
        read,
        store.len() + recorded.len(),
        "every event of both sources was read"
    );
    assert_eq!(
        format!("{inputs:?}"),
        format!("{:?}", whole_history.inputs),
        "the streamed hydration's inputs differ from the whole history's"
    );
    let session = xai_session("s-stream");
    let (whole_estimate, whole_samples) = estimate_from(&session, whole_history).await;
    let (streamed_estimate, streamed_samples) =
        estimate_from(&session, WarmthHistory::from_inputs(inputs, read)).await;
    assert!(!whole_samples.is_empty(), "the fixture gives gap samples");
    assert_eq!(
        streamed_samples, whole_samples,
        "the streamed fold's gap samples differ"
    );
    assert_eq!(
        format!("{streamed_estimate:?}"),
        format!("{whole_estimate:?}"),
        "the streamed fold's estimate differs"
    );
}

/// HF-warmth-stream: hydrating a session from a long recording holds one of
/// its events at a time and keeps only the estimate's inputs: for 50,000
/// events of which 500 are LLM requests, 500 inputs and never more than one
/// decoded event at once (the whole read held all 50,000).
#[test]
fn a_hydration_holds_the_estimates_inputs_not_the_history() {
    const EVENTS: usize = 50_000;
    const EVERY: usize = 100;
    let tmp = tempfile::tempdir().unwrap();
    let events: Vec<SessionEvent> = (0..EVENTS)
        .map(|index| {
            let secs = i64::try_from(index).unwrap();
            if index % EVERY == 0 {
                xai_request(secs, index % (2 * EVERY) == 0)
            } else {
                SessionEvent::log(
                    ah_rest_api_contract::SessionLogLevel::Info,
                    format!("line {index}: {}", "x".repeat(200)),
                    None,
                    u64::try_from((T0 + secs) * 1000).unwrap(),
                )
            }
        })
        .collect();
    let path = recording_of(tmp.path(), "s-large", &events);
    drop(events);
    crate::handlers::sessions::reduced_read_held(true);
    let (inputs, read) = crate::handlers::sessions::merge_reduced_sources_of(
        Vec::new(),
        Some(&path),
        "s-large",
        warmth_input,
    );
    let held = crate::handlers::sessions::reduced_read_held(false);
    assert_eq!(read, EVENTS, "the whole recording was read");
    assert_eq!(inputs.len(), EVENTS / EVERY, "only the requests were kept");
    assert!(
        held <= 1,
        "the hydration held {held} events of the recording at once"
    );
}

/// HF-warmth-stream: a streamed hydration still counts as one history load
/// of its caller (`ah_hub_history_loads_total{caller=cache_warmth}`).
#[tokio::test]
async fn a_streamed_hydration_is_counted_as_a_history_load() {
    let store = crate::models::InMemorySessionStore::new();
    let before = crate::handlers::sessions::history_loads_of("s-counted");
    let _ = crate::handlers::sessions::load_session_history_reduced(
        &store,
        None,
        "s-counted",
        "cache_warmth",
        warmth_input,
    )
    .await;
    assert_eq!(
        crate::handlers::sessions::history_loads_of("s-counted"),
        before + 1,
        "the hydration was not counted as a history load"
    );
}

/// [`SessionHistorySource`] whose hydration reads the whole history and
/// reduces it afterwards (the trait's default `warmth_history`): the W1
/// guard's negative control.
struct WholeHistorySource {
    store: Arc<dyn SessionStore>,
    recordings_dir: std::path::PathBuf,
}

#[async_trait]
impl SessionHistorySource for WholeHistorySource {
    async fn session(&self, _session_id: &str) -> Option<Session> {
        None
    }

    async fn history(&self, session_id: &str) -> Vec<SessionEvent> {
        crate::handlers::sessions::load_session_history(
            self.store.as_ref(),
            Some(&self.recordings_dir),
            session_id,
            "cache_warmth",
        )
        .await
    }
}

/// Wait (at most 300 s: 200,000 events in a debug build) until `tracker`
/// holds `session_id`'s estimate.
async fn hydrated_within(tracker: &CacheWarmthTracker, session_id: &str, what: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    while tracker.hydrated_warmth(session_id).is_none() {
        assert!(std::time::Instant::now() < deadline, "{what}");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// W1: a hydration's work scales with the estimate's inputs, not with the
/// history's length. Over the server's own source
/// ([`CacheWarmthTracker::watch_store`]: the store and the session's
/// recording), a session whose recording holds 200,000 events, of which
/// 1,000 are LLM requests and three are one agent activity, one model
/// selection and one cache report, is hydrated without a whole-history read,
/// folds exactly its 1,003 input events (the fold examines every input event
/// and keeps at most [`MAX_REQUESTS_PER_SESSION`] requests; the 198,997 log
/// lines are never folded), and holds one decoded event of the recording at a
/// time. Negative controls: a source that reads the whole history before
/// reducing it registers one whole-history read, and the tracker's
/// per-event fold over the same 200,000 events examines every one of them.
///
/// Revert check: the server's source reads the whole history and reduces it
/// afterwards (`StoreHistory::warmth_history` is the trait's default).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hydration_of_200k_events_folds_the_estimates_inputs_not_the_history() {
    use crate::handlers::sessions::{history_loads_of, reduced_read_held, whole_history_reads_of};
    const EVENTS: usize = 200_000;
    const EVERY: usize = 200;
    const ID: &str = "w1-long";
    let tmp = tempfile::tempdir().unwrap();
    let events: Vec<SessionEvent> = (0..EVENTS)
        .map(|index| {
            let secs = i64::try_from(index).unwrap();
            match index {
                1 => activity(secs),
                2 => model_selected(secs, "grok-4"),
                3 => agent_cache_report(secs, true, Some(300)),
                _ if index % EVERY == 0 => xai_request(secs, index % (2 * EVERY) == 0),
                _ => SessionEvent::log(
                    ah_rest_api_contract::SessionLogLevel::Info,
                    format!("line {index}"),
                    None,
                    u64::try_from((T0 + secs) * 1000).unwrap(),
                ),
            }
        })
        .collect();
    let inputs = events.iter().filter(|event| warmth_input(event).is_some()).count();
    assert_eq!(inputs, EVENTS / EVERY + 3, "the fixture's input events");
    let path = recording_of(tmp.path(), ID, &events);
    drop(events);

    let db = Arc::new(ah_local_db::Database::open_in_memory().await.expect("a database"));
    let store: Arc<dyn SessionStore> =
        Arc::new(crate::models::DatabaseSessionStore::new(Arc::clone(&db)));
    let tracker = CacheWarmthTracker::builder()
        .recordings_dir(Some(tmp.path().to_path_buf()))
        .build();
    tracker.watch_store(&store);
    let mut session = xai_session(ID);
    session.ended_at = None;
    session.updated_at = Utc::now();

    let loads_before = history_loads_of(ID);
    let whole_before = whole_history_reads_of(ID);
    reduced_read_held(true);
    let steps_before = fold_steps();
    let mut listed = vec![session.clone()];
    tracker.attach_held(&mut listed, true);
    hydrated_within(&tracker, ID, "the session is hydrated").await;
    tracker.settled().await;
    let steps = fold_steps() - steps_before;
    assert_eq!(
        whole_history_reads_of(ID) - whole_before,
        0,
        "the hydration read the whole history"
    );
    assert_eq!(
        steps, inputs,
        "the hydration folded {steps} steps for {EVENTS} events (inputs: {inputs})"
    );
    let held = reduced_read_held(false);
    assert!(
        held <= 1,
        "the hydration held {held} events of the recording at once"
    );
    assert_eq!(
        history_loads_of(ID) - loads_before,
        1,
        "the hydration is one history load"
    );

    // Negative control: the whole history read, then reduced.
    let control = CacheWarmthTracker::builder().build();
    control.set_history_source(Arc::new(WholeHistorySource {
        store: Arc::clone(&store),
        recordings_dir: tmp.path().to_path_buf(),
    }));
    let whole_before = whole_history_reads_of(ID);
    let mut listed = vec![session];
    control.attach_held(&mut listed, true);
    hydrated_within(&control, ID, "the control session is hydrated").await;
    control.settled().await;
    assert_eq!(
        whole_history_reads_of(ID) - whole_before,
        1,
        "the control's whole-history read is registered"
    );
    // Negative control: the tracker's per-event fold (`apply`) over the same
    // events examines every one, far above the inputs.
    let whole = crate::ahr_events::reconstruct_session_events(&path).expect("read back");
    assert_eq!(whole.len(), EVENTS, "the recording reads back whole");
    let steps_before = fold_steps();
    let mut tracked = TrackedSession::default();
    for event in &whole {
        let _ = control.inner.apply(ID, &mut tracked, event);
    }
    let control_steps = fold_steps() - steps_before;
    assert!(
        control_steps >= EVENTS,
        "the control's per-event fold registers every event: {control_steps} for {EVENTS}"
    );
}
