// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests of the roster's feeds and projection (HHP-M3). The list endpoint's
//! behaviour over a store is tested in `tests/roster_running_list.rs`.

use std::collections::HashMap;

use ah_domain_types::{AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::*;
use chrono::{Duration as ChronoDuration, Utc};

use super::*;

/// A session row of `id` with `status` (also the ended-card cache's tests').
pub(crate) fn session(id: &str, status: SessionStatus) -> Session {
    let now = Utc::now();
    Session {
        cost: None,
        id: id.to_string(),
        org_id: Some(ah_local_db::DEFAULT_TENANT_ID.to_string()),
        project_id: None,
        task: TaskInfo {
            prompt: "roster session".to_string(),
            attachments: HashMap::new(),
            labels: HashMap::new(),
        },
        agent: AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Codex,
                version: "latest".to_string(),
            },
            model: "m".to_string(),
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
            snapshot_provider: "vm".to_string(),
            snapshot_preference: Vec::new(),
            mount_path: "/w".to_string(),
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
        llm_provider: None,
        status,
        created_at: now,
        updated_at: now,
        started_at: Some(now),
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

fn ended(mut session: Session) -> Session {
    session.ended_at = Some(Utc::now() - ChronoDuration::minutes(10));
    session
}

fn summary(status: SessionStatus, status_at: chrono::DateTime<Utc>) -> LegacySessionEventSummary {
    LegacySessionEventSummary {
        event_count: 3,
        status: Some(status),
        status_at: Some(status_at),
        latest_event_at: Some(status_at),
        ..LegacySessionEventSummary::default()
    }
}

fn recording(status: SessionStatus, status_at: chrono::DateTime<Utc>) -> Arc<RosterRecording> {
    Arc::new(RosterRecording {
        summary: summary(status, status_at),
        modified_ms: Utc::now().timestamp_millis(),
        list_cost: None,
    })
}

fn set_recording(topics: &ActiveSessions, id: &str, recording: Option<Arc<RosterRecording>>) {
    update_facts(topics, id, |facts| facts.recording = recording.clone());
}

fn status_of(topics: &ActiveSessions, id: &str) -> Option<SessionStatus> {
    topics.get(id).map(|topic| topic.meta().session.status.clone())
}

fn is_active(topics: &ActiveSessions, id: &str) -> bool {
    topics.get(id).is_some_and(|topic| topic.meta().ended.is_none())
}

fn row_record(session: Session, team: TeamScope) -> RosterRowRecord {
    RosterRowRecord {
        manager: None,
        session,
        agent_config: PersistedAgentConfigState::Valid,
        team,
    }
}

#[test]
fn every_status_is_in_the_status_table() {
    // A new status fails to compile here until it is added to ALL_STATUSES.
    fn listed(status: &SessionStatus) -> bool {
        match status {
            SessionStatus::Queued
            | SessionStatus::Provisioning
            | SessionStatus::Running
            | SessionStatus::Pausing
            | SessionStatus::Paused
            | SessionStatus::Resuming
            | SessionStatus::Stopping
            | SessionStatus::Stopped
            | SessionStatus::Completed
            | SessionStatus::Failed
            | SessionStatus::Cancelled
            | SessionStatus::Finished
            | SessionStatus::Reclaimed
            | SessionStatus::Interrupted
            | SessionStatus::PausedByBudget => ALL_STATUSES.contains(status),
        }
    }
    assert!(ALL_STATUSES.iter().all(listed));
    let active = active_statuses().collect::<Vec<_>>();
    assert!(active.contains(&SessionStatus::Running));
    assert!(active.contains(&SessionStatus::PausedByBudget));
    assert!(!active.iter().any(SessionStatus::is_terminal));
    assert!(is_active_status("running") && is_active_status("RUNNING"));
    assert!(!is_active_status("completed") && !is_active_status("nonsense"));
}

#[test]
fn a_written_active_session_enters_and_an_ended_one_does_not() {
    let topics = ActiveSessions::default();
    session_written(
        &topics,
        &session("a", SessionStatus::Running),
        &Some(None),
        ManagerWrite::Unknown,
    );
    session_written(
        &topics,
        &session("b", SessionStatus::Completed),
        &Some(None),
        ManagerWrite::Unknown,
    );
    assert!(is_active(&topics, "a"));
    assert!(topics.get("b").is_none(), "an ended session is not entered");

    // Its later writes reach the topic, a status-less one included.
    let mut renamed = session("a", SessionStatus::Running);
    renamed.task.prompt = "renamed".to_string();
    session_written(&topics, &renamed, &None, ManagerWrite::Unknown);
    let meta = topics.get("a").expect("topic").meta();
    assert_eq!(meta.session.task.prompt, "renamed");
    assert_eq!(
        meta.roster.team,
        Some(None),
        "an unknown team does not erase a known one"
    );

    // Ending it marks the topic ended (the fan-out evicts it later).
    session_written(
        &topics,
        &session("a", SessionStatus::Completed),
        &Some(None),
        ManagerWrite::Unknown,
    );
    assert!(!is_active(&topics, "a"));
    assert!(topics.get("a").is_some());

    session_removed(&topics, "a");
    assert!(topics.get("a").is_none());
}

#[test]
fn a_recording_newer_than_an_ended_row_makes_the_topic_active() {
    let topics = ActiveSessions::default();
    // The row ended ten minutes ago; the session runs again since (a resume
    // the store has not heard of): the recording's later status wins, as in
    // the store path's reconciliation.
    let row = ended(session("r", SessionStatus::Completed));
    rows_resolved(
        &topics,
        &["r".to_string()],
        vec![row_record(row.clone(), Some(None))],
    );
    assert!(topics.get("r").is_none());
    recording_folded_for_test(
        &topics,
        "r",
        Some(recording(SessionStatus::Running, Utc::now())),
    );
    // Entered from the recording with the row unknown; the row then arrives.
    rows_resolved(
        &topics,
        &["r".to_string()],
        vec![row_record(row, Some(None))],
    );
    assert_eq!(status_of(&topics, "r"), Some(SessionStatus::Running));
    assert!(is_active(&topics, "r"));

    // An older recording does not revive an ended row.
    let topics = ActiveSessions::default();
    let row = ended(session("o", SessionStatus::Completed));
    recording_folded_for_test(
        &topics,
        "o",
        Some(recording(
            SessionStatus::Running,
            Utc::now() - ChronoDuration::hours(1),
        )),
    );
    rows_resolved(
        &topics,
        &["o".to_string()],
        vec![row_record(row, Some(None))],
    );
    assert_eq!(status_of(&topics, "o"), Some(SessionStatus::Completed));
    assert!(!is_active(&topics, "o"));
}

#[test]
fn a_recording_only_session_is_entered_and_resolved_absent() {
    let topics = ActiveSessions::default();
    recording_folded_for_test(
        &topics,
        "x",
        Some(recording(SessionStatus::Running, Utc::now())),
    );
    assert!(matches!(
        topics.get("x").expect("topic").meta().roster.row,
        RosterRow::Unknown
    ));
    rows_resolved(&topics, &["x".to_string()], Vec::new());
    let meta = topics.get("x").expect("topic").meta();
    assert!(matches!(meta.roster.row, RosterRow::Absent));
    assert_eq!(meta.session.status, SessionStatus::Running);

    // Its recording ends: the topic ends. Its recording is removed: it goes.
    recording_folded_for_test(
        &topics,
        "x",
        Some(recording(SessionStatus::Completed, Utc::now())),
    );
    assert!(!is_active(&topics, "x"));
    recording_folded_for_test(&topics, "x", None);
    assert!(topics.get("x").is_none());
}

#[test]
fn a_seed_row_older_than_a_write_during_the_seed_is_not_applied() {
    let topics = ActiveSessions::default();
    topics.roster.begin_seeding();
    // The seed read "s" running; before it applies the row, the session ends.
    let stale = session("s", SessionStatus::Running);
    session_written(
        &topics,
        &ended(session("s", SessionStatus::Completed)),
        &Some(None),
        ManagerWrite::Unknown,
    );
    rows_resolved(
        &topics,
        &["s".to_string()],
        vec![row_record(stale, Some(None))],
    );
    topics.roster.end_seeding(true);
    assert!(
        topics.get("s").is_none(),
        "the stale seed row must not enter the session"
    );
    assert!(topics.roster.is_seeded());

    // After the seed, a by-id resolution applies as usual.
    rows_resolved(
        &topics,
        &["t".to_string()],
        vec![row_record(session("t", SessionStatus::Running), Some(None))],
    );
    assert!(is_active(&topics, "t"));
}

#[test]
fn a_failed_seed_leaves_the_roster_unseeded() {
    let topics = ActiveSessions::default();
    topics.roster.begin_seeding();
    topics.roster.end_seeding(false);
    assert!(!topics.roster.is_seeded());
}

#[test]
fn a_priority_change_reaches_the_row() {
    let topics = ActiveSessions::default();
    session_written(
        &topics,
        &session("p", SessionStatus::Running),
        &Some(None),
        ManagerWrite::Unknown,
    );
    let raised = ah_domain_types::SessionPriority::High;
    priority_changed(&topics, "p", raised);
    assert_eq!(
        topics.get("p").expect("topic").meta().session.priority,
        raised
    );
    // No topic: nothing is entered.
    priority_changed(&topics, "none", raised);
    assert!(topics.get("none").is_none());
}

/// HHP-M6: `session_for` answers a stream open's row check from the roster:
/// only once seeded, only a held stored row, by the store's scope rule.
#[test]
fn session_for_answers_a_held_row_in_scope_once_seeded() {
    let topics = ActiveSessions::default();
    let org = ah_local_db::DEFAULT_TENANT_ID;
    session_written(
        &topics,
        &session("a", SessionStatus::Running),
        &Some(Some("t1".into())),
        ManagerWrite::Unknown,
    );
    assert!(
        session_for(&topics, "a", org, None).is_none(),
        "not seeded yet"
    );
    topics.roster.begin_seeding();
    topics.roster.end_seeding(true);
    assert!(session_for(&topics, "a", org, None).is_some(), "org-wide");
    assert!(
        session_for(&topics, "a", org, Some("t1")).is_some(),
        "its team"
    );
    assert!(
        session_for(&topics, "a", org, Some("t2")).is_none(),
        "another team's"
    );
    assert!(
        session_for(&topics, "a", "11111111-1111-1111-1111-111111111111", None).is_none(),
        "another organization's"
    );
    assert!(
        session_for(&topics, "missing", org, None).is_none(),
        "not held"
    );
    let mut unscoped = session("u", SessionStatus::Running);
    unscoped.org_id = None;
    session_written(&topics, &unscoped, &Some(None), ManagerWrite::Unknown);
    assert!(
        session_for(&topics, "u", org, None).is_none(),
        "a row without an organization is the store's to decide"
    );
}

#[test]
fn scope_follows_the_store_rules() {
    let row = session("s", SessionStatus::Running);
    let org = ah_local_db::DEFAULT_TENANT_ID;
    assert!(in_scope(&row, &Some(None), org, None, true));
    assert!(
        in_scope(&row, &Some(Some("t1".into())), org, None, true),
        "an org-wide list shows team rows"
    );
    assert!(in_scope(
        &row,
        &Some(Some("t1".into())),
        org,
        Some("t1"),
        true
    ));
    assert!(!in_scope(
        &row,
        &Some(Some("t1".into())),
        org,
        Some("t2"),
        true
    ));
    assert!(
        in_scope(&row, &Some(None), org, Some("t2"), true),
        "an org-level row shows in every team"
    );
    assert!(
        !in_scope(&row, &None, org, Some("t2"), true),
        "an unknown owner fails closed"
    );
    let mut other = row.clone();
    other.org_id = Some("11111111-1111-1111-1111-111111111111".to_string());
    assert!(!in_scope(&other, &Some(None), org, None, true));
}

/// [`recording_folded`] with an already-built recording (the summary row's
/// encoding is the maintainer's, tested with it).
fn recording_folded_for_test(
    topics: &ActiveSessions,
    id: &str,
    recording: Option<Arc<RosterRecording>>,
) {
    set_recording(topics, id, recording);
}

/// Hub Hot-Path Performance L9: the roster carries each session's Manager
/// settings, kept current by the writes that keep its row current (what an
/// inbox item's `manager` is filled from, with no read per poll): a write of
/// the whole session sets them, a write of the public session alone keeps
/// them, and a row read (the seed after a restart) fills them when the
/// roster holds none.
#[test]
fn the_roster_carries_the_manager_settings_through_its_writes() {
    let manager = ManagerRequest {
        auto_answer: vec![ah_domain_types::AutoAnswerCategory::Questions],
        ..ManagerRequest::default()
    };
    let topics = ActiveSessions::default();
    let running = session("m", SessionStatus::Running);
    session_written(
        &topics,
        &running,
        &Some(None),
        ManagerWrite::Known(Some(&manager)),
    );
    assert_eq!(manager_of(&topics, "m").as_deref(), Some(&manager));
    // An update that holds only the public session (a status publication).
    session_written(&topics, &running, &Some(None), ManagerWrite::Unknown);
    assert_eq!(manager_of(&topics, "m").as_deref(), Some(&manager), "kept");
    // A row read after the write does not undo it.
    let mut stale = row_record(running.clone(), Some(None));
    stale.manager = None;
    rows_resolved(&topics, &["m".to_string()], vec![stale]);
    assert_eq!(
        manager_of(&topics, "m").as_deref(),
        Some(&manager),
        "the write's"
    );
    // The whole session written without settings clears them.
    session_written(&topics, &running, &Some(None), ManagerWrite::Known(None));
    assert_eq!(manager_of(&topics, "m"), None);

    // After a restart the seed's row read enters them.
    let restarted = ActiveSessions::default();
    let mut row = row_record(session("r", SessionStatus::Running), Some(None));
    row.manager = Some(manager.clone());
    rows_resolved(&restarted, &["r".to_string()], vec![row]);
    assert_eq!(manager_of(&restarted, "r").as_deref(), Some(&manager));
    // A write of the public session alone then keeps them.
    session_written(
        &restarted,
        &session("r", SessionStatus::Running),
        &Some(None),
        ManagerWrite::Unknown,
    );
    assert_eq!(manager_of(&restarted, "r").as_deref(), Some(&manager));
    assert_eq!(manager_of(&restarted, "absent"), None);
}

// ---------------------------------------------------------------------------
// The bounded wait for the startup seed
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_seed_wait_returns_at_once_without_a_seed() {
    let topics = ActiveSessions::default();
    let fallbacks = seed_fallbacks_total();
    let started = std::time::Instant::now();
    assert!(!topics.roster.await_seeded(Duration::from_secs(5)).await);
    assert!(started.elapsed() < Duration::from_millis(500));
    assert_eq!(
        seed_fallbacks_total(),
        fallbacks,
        "no seed, no fallback counted"
    );

    topics.roster.begin_seeding();
    topics.roster.end_seeding(true);
    assert!(topics.roster.await_seeded(Duration::from_secs(5)).await);
}

#[tokio::test]
async fn the_seed_wait_ends_with_the_seed() {
    let topics = Arc::new(ActiveSessions::default());
    topics.roster.begin_seeding();
    let ending = Arc::clone(&topics);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        ending.roster.end_seeding(true);
    });
    let fallbacks = seed_fallbacks_total();
    let started = std::time::Instant::now();
    assert!(topics.roster.await_seeded(Duration::from_secs(5)).await);
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_millis(90),
        "it waited for the seed: {waited:?}"
    );
    assert!(waited < Duration::from_secs(2), "and no longer: {waited:?}");
    assert_eq!(seed_fallbacks_total(), fallbacks);
}

#[tokio::test]
async fn a_seed_that_outlasts_the_wait_or_fails_falls_back_counted() {
    let topics = Arc::new(ActiveSessions::default());
    topics.roster.begin_seeding();
    let fallbacks = seed_fallbacks_total();
    let started = std::time::Instant::now();
    assert!(!topics.roster.await_seeded(Duration::from_millis(100)).await);
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_millis(90) && waited < Duration::from_secs(2),
        "bounded: {waited:?}"
    );
    assert_eq!(
        seed_fallbacks_total(),
        fallbacks + 1,
        "a timeout is counted"
    );

    let ending = Arc::clone(&topics);
    let started = std::time::Instant::now();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        ending.roster.end_seeding(false);
    });
    assert!(!topics.roster.await_seeded(Duration::from_secs(5)).await);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "a failed seed ends the wait at once"
    );
    assert_eq!(
        seed_fallbacks_total(),
        fallbacks + 2,
        "a failed seed is counted"
    );
    let rendered = ah_hub_metrics::hub().render();
    for reason in ["timeout", "failed"] {
        assert!(
            rendered.contains(&format!(
                "ah_hub_roster_seed_fallbacks_total{{reason=\"{reason}\"}}"
            )),
            "{reason} is exported"
        );
    }
}

#[test]
fn a_write_after_the_seed_is_scheduled_is_kept_from_the_seed() {
    let topics = ActiveSessions::default();
    // Scheduled; the session ends before the seed task starts and reads it.
    topics.roster.begin_seeding();
    session_written(
        &topics,
        &ended(session("s", SessionStatus::Completed)),
        &Some(None),
        ManagerWrite::Unknown,
    );
    topics.roster.begin_seeding();
    rows_resolved(
        &topics,
        &["s".to_string()],
        vec![row_record(session("s", SessionStatus::Running), Some(None))],
    );
    topics.roster.end_seeding(true);
    assert!(topics.get("s").is_none(), "the stale row is not applied");
}

/// A request that arrives while the startup seed is still running (a
/// reconnect batch on a hub whose seed is slower than the bench's) waits for
/// the seed and is answered from memory, with every connection of both pools
/// held. The revert check is a seed that outlasts [`SEED_WAIT`]: the request
/// then falls back to the store, which the held pools keep from answering,
/// and the fallback is counted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_during_the_seed_waits_for_it_and_reads_no_store() {
    const TEAM_A: &str = "aaaaaaaa-0000-4000-8000-000000000001";
    const RUNNING: &str = "running-in-a";
    let dir = tempfile::tempdir().expect("temp dir");
    let config = crate::ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind address"),
        database_path: dir.path().join("rest.sqlite").to_string_lossy().to_string(),
        ..crate::ServerConfig::default()
    };
    {
        let (state, aborts) =
            crate::dependencies::DefaultServerDependencies::new_read_only(config.clone())
                .await
                .expect("server state")
                .into_state_with_abort_handles();
        sqlx::query(
            "INSERT INTO sessions (id, org_id, team_id, status, started_at) \
             VALUES (?, ?, ?, 'running', '2026-11-28T00:00:00.000Z')",
        )
        .bind(RUNNING)
        .bind(ah_local_db::DEFAULT_TENANT_ID)
        .bind(TEAM_A)
        .execute(state.db.pool())
        .await
        .expect("insert a session");
        for abort in aborts {
            abort.abort();
        }
    }
    let (state, aborts) = crate::dependencies::DefaultServerDependencies::new_read_only(config)
        .await
        .expect("server state")
        .into_state_with_abort_handles();
    let topics = state.session_store.active_sessions().expect("the store keeps topics");
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !topics.roster.is_seeded() {
        assert!(std::time::Instant::now() < deadline, "the roster is seeded");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        topics.get(RUNNING).is_some(),
        "the seed entered the running session"
    );
    let team = ah_local_db::TeamContext::new(
        ah_local_db::TenantContext::default(),
        Some(ah_local_db::TeamId::new(TEAM_A).expect("team id")),
    );
    let may_address = || {
        let state = state.clone();
        let team = team.clone();
        async move {
            crate::handlers::sessions::caller_may_address_session(
                &state,
                &team,
                &Default::default(),
                &Default::default(),
                RUNNING,
            )
            .await
        }
    };

    // Every connection of both pools held.
    let mut held = Vec::new();
    for pool in [state.db.pool(), state.db.read_pool()] {
        for _ in 0..pool.options().get_max_connections() {
            match tokio::time::timeout(Duration::from_secs(1), pool.acquire()).await {
                Ok(Ok(connection)) => held.push(connection),
                _ => break,
            }
        }
    }
    assert!(!held.is_empty(), "the pools' connections are held");

    // The seed is running again (as right after a start): the request waits
    // for its end, 300 ms later, and is answered from what it entered.
    topics.roster.seeded.store(false, Ordering::Release);
    topics.roster.begin_seeding();
    let ending = Arc::clone(&topics);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        ending.roster.end_seeding(true);
    });
    let fallbacks = seed_fallbacks_total();
    let started = std::time::Instant::now();
    let answer = tokio::time::timeout(Duration::from_secs(5), may_address())
        .await
        .expect("answered with every connection held")
        .expect("answered without an error");
    let waited = started.elapsed();
    assert!(answer, "team A may address its running session");
    assert!(
        waited >= Duration::from_millis(250) && waited < SEED_WAIT,
        "it waited for the seed, and no longer: {waited:?}"
    );
    assert_eq!(seed_fallbacks_total(), fallbacks, "no fallback");

    // The revert check: a seed that outlasts the wait sends the request to
    // the store, which answers nothing while the pools are held.
    topics.roster.seeded.store(false, Ordering::Release);
    topics.roster.begin_seeding();
    let started = std::time::Instant::now();
    let store_path =
        tokio::time::timeout(SEED_WAIT + Duration::from_millis(500), may_address()).await;
    assert!(
        !matches!(store_path, Ok(Ok(true))),
        "without the seed the store is asked, and the held pools keep it from answering: {store_path:?}"
    );
    assert!(started.elapsed() >= SEED_WAIT, "the wait is the bound");
    assert_eq!(
        seed_fallbacks_total(),
        fallbacks + 1,
        "the timeout is counted"
    );

    topics.roster.end_seeding(true);
    drop(held);
    for abort in aborts {
        abort.abort();
    }
}
