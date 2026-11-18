// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests of the inbox's wait fold, its tracker's hydration, its
//! settings and the served inbox. The events are built with the contract's
//! own constructors, as recorders report them.
//!
//! The tests of the served inbox (`inbox_for`) run on
//! `MockServerDependencies`, the server's in-memory dependency set. That is
//! justified because what they cover is the inbox over sessions that exist
//! only as a recording: a store that holds no session row is exactly the case
//! under test, the in-memory store implements the same `SessionStore` trait
//! the daemon's SQLite store does, and the recordings are real `events.ahr`
//! files written by the server's own writer in a temporary directory. The
//! daemon end to end is covered by
//! `crates/ah-cli/tests/session_state_scenarios_e2e.rs`.

use std::time::Duration;

use ah_domain_types::SessionPriority;
use ah_inbox::InboxItemKind as Kind;
use ah_rest_api_contract::{
    AwaitingInputKind, InboxBoost, InboxBoostReason, InboxDegradedServer, InboxItem, InboxItemKind,
    InboxResponse, InboxSessionSummary, SessionAgentQuestionKind, SessionDeliverer, SessionEvent,
    SessionStatus,
};

use super::*;

const T0: u64 = 1_800_000_000_000;

fn at(offset_secs: u64) -> u64 {
    T0 + offset_secs * 1000
}

fn time(offset_secs: u64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(i64::try_from(at(offset_secs)).expect("time")).expect("time")
}

fn parked(offset: u64) -> SessionEvent {
    SessionEvent::session_awaiting_input("claude-stop-hook", at(offset))
}

fn question(offset: u64, text: &str) -> SessionEvent {
    SessionEvent::agent_question(
        "q-1",
        SessionAgentQuestionKind::FreeForm,
        text,
        &[],
        at(offset),
    )
}

fn status(offset: u64, status: SessionStatus) -> SessionEvent {
    SessionEvent::status(status, at(offset))
}

/// A permission gate's question: its options carry ACP permission kinds, as
/// the REST ACP client reports a `session/request_permission`.
fn gate(offset: u64) -> SessionEvent {
    let option = |id: &str, kind| ah_rest_api_contract::SessionAgentQuestionOption {
        id: Some(id.into()),
        label: id.into(),
        permission: Some(kind),
        ..Default::default()
    };
    SessionEvent::agent_question(
        "acp-question-s1-0",
        SessionAgentQuestionKind::Confirmation,
        "Permission requested for tool call rm-1",
        &[
            option(
                "allow_once",
                ah_rest_api_contract::PermissionOptionKind::AllowOnce,
            ),
            option(
                "reject_once",
                ah_rest_api_contract::PermissionOptionKind::RejectOnce,
            ),
        ],
        at(offset),
    )
}

/// A question whose options carry permission kinds is a permission gate,
/// whichever of the park's reports comes first; a question with plain options
/// is not (`specs/Agent-Question-Automation.md` § "Answering a permission
/// gate").
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Agent-Question-Automation.md#answering-a-permission-gate
#[test]
fn test_a_question_with_permission_options_is_a_permission_gate() {
    let pending =
        SessionEvent::session_awaiting_input_kind("r", AwaitingInputKind::QuestionPending, at(11));
    for events in [
        vec![gate(10), parked(11)],
        vec![parked(10), gate(11)],
        vec![pending.clone(), gate(12)],
        vec![gate(10), pending],
    ] {
        assert_eq!(
            WaitFold::of(&events).waiting().map(|w| w.kind),
            Some(Kind::PermissionGate),
            "{events:?}"
        );
    }
    assert_eq!(
        WaitFold::of(&[question(10, "Rebase?"), parked(11)]).waiting().map(|w| w.kind),
        Some(Kind::BlockedQuestion)
    );
}

/// NI-M3: a `session.activity.state` other than `waiting_on_operator`
/// releases a park; `waiting_on_operator` and an unreadable payload do not,
/// and a later park opens a new wait
/// (`specs/Session-Activity-States.md` § Where the state is computed and how
/// it travels).
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Session-Activity-States.md#where-the-state-is-computed-and-how-it-travels
#[test]
fn test_ni_m3_a_published_state_other_than_waiting_on_operator_releases_the_park() {
    let state = |offset: u64, state: &str| {
        SessionEvent::session_activity_observation(
            ah_agent_activity::STATE_EVENT,
            format!(
                r#"{{"state":"{state}","source":"claude-task-ledger","since":{}}}"#,
                at(offset)
            ),
            at(offset),
        )
    };
    for released in ["working", "waiting_on_background", "idle"] {
        let events = [parked(10), state(11, released)];
        assert!(WaitFold::of(&events).waiting().is_none(), "{released}");
        assert!(WaitFold::is_relevant(&events[1]));
    }
    // A published `ended` is one execution's exit: the final status that
    // follows it decides (NI-OD5).
    assert!(WaitFold::of(&[parked(10), state(11, "ended")]).waiting().is_some());
    let held = [
        state(9, "waiting_on_operator"),
        parked(10),
        state(11, "waiting_on_operator"),
    ];
    assert_eq!(
        WaitFold::of(&held).waiting().map(|w| w.since),
        Some(time(10))
    );
    let garbled = SessionEvent::session_activity_observation(
        ah_agent_activity::STATE_EVENT,
        "not json",
        at(11),
    );
    assert!(WaitFold::of(&[parked(10), garbled]).waiting().is_some());
    // Another observation is not the state.
    let other = SessionEvent::session_activity_observation(
        ah_agent_activity::SNAPSHOT_EVENT,
        r#"{"state":"working"}"#,
        at(11),
    );
    assert!(!WaitFold::is_relevant(&other));
    assert!(WaitFold::of(&[parked(10), other]).waiting().is_some());
    // A park after the release is a new wait.
    let again = [parked(10), state(11, "working"), parked(20)];
    assert_eq!(
        WaitFold::of(&again).waiting().map(|w| w.since),
        Some(time(20))
    );
}

/// NI-M3, NI-AREQ1: once the recorder publishes `session.activity.state`,
/// a tool call or user input does not release its park. A sub-agent's tool
/// calls reach the server as `tool_use` while the main agent's question is
/// open (the session watcher forwards sub-agent transcripts too), and a
/// question needs input whatever else runs. Only a resume, a published state
/// other than `waiting_on_operator` or a dismissing status releases it. A
/// recorder that publishes no state keeps the old release on any tool call
/// or input (`test_wait_fold_parks_and_releases`).
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Session-Activity-States.md#where-the-state-is-computed-and-how-it-travels
#[test]
fn test_ni_m3_a_tool_call_does_not_release_a_park_once_the_state_is_published() {
    let state = |offset: u64, state: &str| {
        SessionEvent::session_activity_observation(
            ah_agent_activity::STATE_EVENT,
            format!(
                r#"{{"state":"{state}","source":"native-question","since":{}}}"#,
                at(offset)
            ),
            at(offset),
        )
    };
    let tool = |offset: u64| {
        SessionEvent::tool_use(
            "Bash".to_string(),
            "ls".to_string(),
            "toolu_sub_1".to_string(),
            ah_rest_api_contract::SessionToolStatus::Started,
            at(offset),
        )
    };
    let input = |offset: u64| {
        SessionEvent::user_input(
            "sub-agent prompt".to_string(),
            "text",
            None,
            None,
            at(offset),
        )
    };
    let open = [
        state(9, "waiting_on_operator"),
        question(10, "Rebase?"),
        tool(11),
        input(12),
    ];
    let fold = WaitFold::of(&open);
    let waiting = fold.waiting().expect("the question still waits");
    assert_eq!(
        (waiting.kind, waiting.since),
        (Kind::BlockedQuestion, time(10))
    );
    // A state published only after the park counts as well.
    let late = [
        question(10, "Rebase?"),
        state(10, "waiting_on_operator"),
        tool(11),
    ];
    assert!(WaitFold::of(&late).waiting().is_some(), "state after park");
    // The releases that remain. Of the final statuses only a dismissal
    // releases a question, which outlives its agent's exit (operator
    // decision, 2026-11-10; the test below).
    for release in [
        SessionEvent::session_resumed(SessionDeliverer::Human, at(13)),
        state(13, "working"),
        status(13, SessionStatus::Cancelled),
    ] {
        let events: Vec<_> = open.iter().cloned().chain([release.clone()]).collect();
        assert_eq!(WaitFold::of(&events).waiting(), None, "{release:?}");
    }
    let exited: Vec<_> =
        open.iter().cloned().chain([status(13, SessionStatus::Completed)]).collect();
    assert!(WaitFold::of(&exited).waiting().is_some(), "completed");
    // A payload that does not parse is no published state: the old rule.
    let garbled =
        SessionEvent::session_activity_observation(ah_agent_activity::STATE_EVENT, "{", at(9));
    assert_eq!(
        WaitFold::of(&[garbled, question(10, "?"), tool(11)]).waiting(),
        None
    );
}

/// The inbox lists what the session list lists: a session that exists only
/// as a recording (no store row, as a recorded launch whose row write failed
/// or never ran) and parks is an inbox item, under the session list's tenant
/// and filter rules (single-user mode only, not under a project filter or
/// another organization's filter). A recording-only session that was released
/// or has a final outcome is not an item.
///
/// The recordings are real `events.ahr` files written by the server's own
/// writer, and the state is the mock dependencies' in-memory store with no
/// rows: the defect is exactly that the store holds none.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#how-the-server-serves-it
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_ni_m3_the_inbox_lists_a_recording_only_session() {
    let temp = tempfile::TempDir::new().expect("recordings tempdir");
    let recordings_dir = temp.path().join("recordings");
    let writer = crate::ahr_events::AhrEventWriterRegistry::new(
        recordings_dir.clone(),
        ah_core::EventStoragePolicy::AhrOnly,
    );
    let recordings: [(&str, Vec<SessionEvent>); 3] = [
        (
            "recording-only-parked",
            vec![status(1, SessionStatus::Running), parked(10)],
        ),
        (
            "recording-only-released",
            vec![
                status(1, SessionStatus::Running),
                parked(10),
                SessionEvent::session_resumed(SessionDeliverer::Human, at(11)),
            ],
        ),
        (
            "recording-only-completed",
            vec![
                status(1, SessionStatus::Running),
                parked(10),
                status(12, SessionStatus::Completed),
            ],
        ),
    ];
    for (id, events) in &recordings {
        for event in events {
            writer.write_event(id, event, 0).expect("write recording event");
        }
        writer.flush_session(id);
    }
    let state_in = |mode: crate::config::DeploymentMode| {
        let recordings_dir = recordings_dir.clone();
        async move {
            let state =
                crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig {
                    recordings_dir: Some(recordings_dir),
                    deployment_mode: mode,
                    ..Default::default()
                })
                .await
                .expect("mock dependencies")
                .into_state();
            crate::recording_summaries::catch_up(&state).await.expect("recording summaries");
            state
        }
    };
    let org = ah_local_db::DEFAULT_TENANT_ID;
    let listed = |inbox: InboxResponse| {
        inbox.items.into_iter().map(|item| item.session.id).collect::<Vec<_>>()
    };

    let state = state_in(crate::config::DeploymentMode::SingleUser).await;
    let inbox = inbox_for(&state, &FilterQuery::default(), org, None, true)
        .await
        .expect("inbox");
    assert_eq!(listed(inbox.clone()), vec!["recording-only-parked"]);
    assert_eq!(
        inbox.items[0].id,
        format!("recording-only-parked@{}", at(10)),
        "the wait starts at the recorded park"
    );

    // The session list's filter rules: a project or another organization
    // narrows recording-only sessions away (they carry neither), the
    // caller's own organization does not.
    let project = FilterQuery {
        project_id: Some("p-1".to_string()),
        ..FilterQuery::default()
    };
    let inbox = inbox_for(&state, &project, org, None, true).await.expect("inbox");
    assert!(listed(inbox).is_empty(), "a project filter");
    let other_org = FilterQuery {
        org_id: Some("11111111-1111-1111-1111-111111111111".to_string()),
        ..FilterQuery::default()
    };
    let inbox = inbox_for(&state, &other_org, org, None, true).await.expect("inbox");
    assert!(listed(inbox).is_empty(), "another organization");
    let own_org = FilterQuery {
        org_id: Some(org.to_string()),
        ..FilterQuery::default()
    };
    let inbox = inbox_for(&state, &own_org, org, None, true).await.expect("inbox");
    assert_eq!(listed(inbox), vec!["recording-only-parked"], "own org");

    // A multi-tenant server never lists unscoped recordings.
    let hosted = state_in(crate::config::DeploymentMode::MultiTenant).await;
    let inbox = inbox_for(&hosted, &FilterQuery::default(), org, None, false)
        .await
        .expect("inbox");
    assert!(listed(inbox).is_empty(), "hosted");
    // The caller's scope decides, not the deployment mode alone: a caller
    // that may not see unscoped sessions sees no recording-only one.
    let inbox = inbox_for(&state, &FilterQuery::default(), org, None, false)
        .await
        .expect("inbox");
    assert!(listed(inbox).is_empty(), "allow_unscoped = false");
}

/// The inbox has no pages, so it does not inherit the session list's page
/// window over recordings (the newest few hundred by modification time). A
/// parked session stops writing to its recording, so once enough newer
/// recordings exist the window would drop it although nothing answered it.
/// The inbox reads every recording's summary; a recording that changes is
/// folded again (here: its session completes and leaves the inbox).
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#how-the-server-serves-it
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_ni_m3_a_parked_recording_older_than_the_list_window_stays_in_the_inbox() {
    let temp = tempfile::TempDir::new().expect("recordings tempdir");
    let recordings_dir = temp.path().join("recordings");
    let writer = crate::ahr_events::AhrEventWriterRegistry::new(
        recordings_dir.clone(),
        ah_core::EventStoragePolicy::AhrOnly,
    );
    let parked_id = "recording-only-parked-long-ago";
    for event in [status(1, SessionStatus::Running), parked(10)] {
        writer.write_event(parked_id, &event, 0).expect("write recording event");
    }
    writer.flush_session(parked_id);
    let parked_path = crate::ahr_events::events_ahr_path(&recordings_dir, parked_id);
    let a_day_ago = std::time::SystemTime::now() - Duration::from_secs(24 * 60 * 60);
    std::fs::File::options()
        .write(true)
        .open(&parked_path)
        .and_then(|file| file.set_modified(a_day_ago))
        .expect("age the parked recording");
    // More newer recordings than the list's default window (200) holds.
    for index in 0..250 {
        let id = format!("recording-only-newer-{index:03}");
        writer
            .write_event(&id, &status(20, SessionStatus::Completed), 0)
            .expect("write recording event");
        writer.flush_session(&id);
    }
    let state = crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig {
        recordings_dir: Some(recordings_dir.clone()),
        deployment_mode: crate::config::DeploymentMode::SingleUser,
        ..Default::default()
    })
    .await
    .expect("mock dependencies")
    .into_state();
    crate::recording_summaries::catch_up(&state).await.expect("recording summaries");
    let org = ah_local_db::DEFAULT_TENANT_ID;
    let ids = |inbox: InboxResponse| {
        inbox.items.into_iter().map(|item| item.session.id).collect::<Vec<_>>()
    };

    let inbox = inbox_for(&state, &FilterQuery::default(), org, None, true)
        .await
        .expect("inbox");
    assert_eq!(ids(inbox), vec![parked_id]);
    // Read again: the same answer.
    let inbox = inbox_for(&state, &FilterQuery::default(), org, None, true)
        .await
        .expect("inbox");
    assert_eq!(ids(inbox), vec![parked_id]);

    // The session completes: its recording changes and is folded again.
    writer
        .write_event(parked_id, &status(30, SessionStatus::Completed), 0)
        .expect("write recording event");
    writer.flush_session(parked_id);
    crate::recording_summaries::catch_up(&state).await.expect("recording summaries");
    let inbox = inbox_for(&state, &FilterQuery::default(), org, None, true)
        .await
        .expect("inbox");
    assert!(ids(inbox).is_empty(), "a completed session is no item");
}

/// The inbox reads no recording: the sessions the store does not hold come
/// from their recording summaries (`crate::recording_summaries`). The daemon
/// writes a recording for every recorded session, and those of the active
/// sessions keep growing; reading them would decode every active recording
/// on each park and release (the cache-expiry notifier reads the inbox on
/// each). A store-backed session is not repeated from its recording.
///
/// The store is the mock dependencies' in-memory one, as in
/// `test_ni_m3_the_inbox_lists_a_recording_only_session`.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#how-the-server-serves-it
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_ni_m3_the_inbox_does_not_read_the_recordings_of_store_backed_sessions() {
    let temp = tempfile::TempDir::new().expect("recordings tempdir");
    let recordings_dir = temp.path().join("recordings");
    let state = crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig {
        recordings_dir: Some(recordings_dir.clone()),
        deployment_mode: crate::config::DeploymentMode::SingleUser,
        ..Default::default()
    })
    .await
    .expect("mock dependencies")
    .into_state();
    let request: ah_rest_api_contract::CreateTaskRequest =
        serde_json::from_value(serde_json::json!({
            "prompt": "store-backed",
            "repo": {"mode": "none"},
            "runtime": {"type": "local"},
            "output": {"format": "text", "flavor": "native"},
            "agents": [{
                "agent": {"software": "claude", "version": "latest"},
                "model": "test-model",
                "count": 1,
            }],
        }))
        .expect("a minimal task request");
    let store_backed = state
        .session_store
        .create_session(&request)
        .await
        .expect("create a store-backed session")
        .pop()
        .expect("one session");
    let writer = crate::ahr_events::AhrEventWriterRegistry::new(
        recordings_dir.clone(),
        ah_core::EventStoragePolicy::AhrOnly,
    );
    let recording_only = "recording-only-parked";
    for id in [store_backed.as_str(), recording_only] {
        for event in [status(1, SessionStatus::Running), parked(10)] {
            writer.write_event(id, &event, 0).expect("write recording event");
        }
        writer.flush_session(id);
    }
    crate::recording_summaries::catch_up(&state).await.expect("recording summaries");
    let paths = [store_backed.as_str(), recording_only]
        .map(|id| crate::ahr_events::events_ahr_path(&recordings_dir, id));
    let decodes = || {
        paths
            .each_ref()
            .map(|path| crate::ahr_events::session_info_decodes::count(path))
    };
    let folded = decodes();

    let inbox = inbox_for(
        &state,
        &FilterQuery::default(),
        ah_local_db::DEFAULT_TENANT_ID,
        None,
        true,
    )
    .await
    .expect("inbox");
    assert_eq!(decodes(), folded, "the inbox decodes no recording");
    let recorded = inbox.items.iter().filter(|item| item.session.id == recording_only).count();
    assert_eq!(recorded, 1, "the recording-only session, from its summary");
}

/// An open question outlives its agent (operator decision, 2026-11-10): a
/// question, permission or login wait survives a published `ended` and the
/// final statuses that only say the process ended, and ends on an answer or
/// a dismissal (`cancelled`, `reclaimed`). A turn-end wait survives a
/// published `ended` too, and ends on every final status but `stopped` and
/// `interrupted` (NI-OD5, `test_ni_od5_a_turn_end_outlives_a_stop_and_a_lost_execution`).
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Session-Activity-States.md#a-question-outlives-its-agent
#[test]
fn test_ni_m3_an_open_question_outlives_the_agent_and_a_turn_end_does_not() {
    let ended = SessionEvent::session_activity_observation(
        ah_agent_activity::STATE_EVENT,
        format!(r#"{{"state":"ended","since":{}}}"#, at(20)),
        at(20),
    );
    let login = SessionEvent::login_required("login-1", "anthropic", "claude", at(10));
    let pending = SessionEvent::session_awaiting_input_kind(
        "question-pipe",
        AwaitingInputKind::QuestionPending,
        at(10),
    );
    let approval = SessionEvent::approval_required(
        "approval-1",
        "publication.approve",
        "Send an introduction",
        at(10),
    );
    let questions = [question(10, "?"), login, approval, pending];
    let exits = [
        SessionStatus::Stopped,
        SessionStatus::Interrupted,
        SessionStatus::Completed,
        SessionStatus::Failed,
        SessionStatus::Finished,
    ];
    for asked in &questions {
        let fold = WaitFold::of([asked, &ended]);
        assert!(fold.waiting().is_some(), "{asked:?} then ended");
        for exit in &exits {
            let fold = WaitFold::of([asked, &ended, &status(21, exit.clone())]);
            assert!(fold.waiting().is_some(), "{asked:?} then {exit:?}");
            assert!(
                fold.waiting_in(Some(exit)).is_some(),
                "{asked:?} in {exit:?}"
            );
        }
        for dismissal in [SessionStatus::Cancelled, SessionStatus::Reclaimed] {
            let fold = WaitFold::of([asked, &status(21, dismissal.clone())]);
            assert!(fold.waiting().is_none(), "{asked:?} then {dismissal:?}");
            let fold = WaitFold::of([asked]);
            assert!(
                fold.waiting_in(Some(&dismissal)).is_none(),
                "{asked:?} in {dismissal:?}"
            );
        }
        let answered = SessionEvent::session_resumed(SessionDeliverer::Human, at(30));
        assert!(WaitFold::of([asked, &ended, &answered]).waiting().is_none());
    }
    for exit in exits.iter().chain(&[SessionStatus::Cancelled]) {
        let fold = WaitFold::of([&parked(10), &status(21, exit.clone())]);
        let kept = matches!(exit, SessionStatus::Stopped | SessionStatus::Interrupted);
        assert_eq!(fold.waiting().is_some(), kept, "a turn end then {exit:?}");
        assert_eq!(
            WaitFold::of([&parked(10)]).waiting_in(Some(exit)).is_some(),
            kept,
            "a turn end in {exit:?}"
        );
        assert!(WaitFold::is_relevant(&status(21, exit.clone())), "{exit:?}");
    }
    assert!(WaitFold::of([&parked(10), &ended]).waiting().is_some());
}

/// NI-OD5 (operator decision, 2026-11-10): a deliberate stop (`stopped`) and
/// a lost execution (`interrupted`) end an execution, not the session. A
/// turn end's wait outlives both, in the inbox and in the session view
/// alike, and a published `ended` releases it no more than it releases a
/// question: only the final status that follows decides. Without an open
/// wait the view shows the status itself, never `ended`; the statuses that
/// end the session's work still read `ended`.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Session-Activity-States.md#a-stop-or-a-lost-execution-does-not-end-a-session
#[test]
fn test_ni_od5_a_turn_end_outlives_a_stop_and_a_lost_execution() {
    let published = |offset: u64, state: &str| {
        SessionEvent::session_activity_observation(
            ah_agent_activity::STATE_EVENT,
            format!(
                r#"{{"state":"{state}","source":"claude-task-ledger","since":{}}}"#,
                at(offset)
            ),
            at(offset),
        )
    };
    let view = |fold: &WaitFold, status: &SessionStatus| {
        let mut activity = ah_rest_api_contract::SessionActivity::default();
        fold.project(&mut activity, Some(status));
        activity
    };
    let turn_end = [
        published(9, "waiting_on_operator"),
        parked(10),
        published(20, "ended"),
    ];
    for dormant in [SessionStatus::Stopped, SessionStatus::Interrupted] {
        // The status as an event of the timeline (a recorder's final
        // status), and as the store's row only (a stop the store wrote, a
        // daemon's startup reconciliation).
        let with_event = WaitFold::of(turn_end.iter().chain([&status(21, dormant.clone())]));
        let row_only = WaitFold::of(&turn_end);
        for fold in [&with_event, &row_only] {
            assert_eq!(
                fold.waiting_in(Some(&dormant)).map(|w| w.kind),
                Some(Kind::EndedTurn),
                "the inbox keeps a turn end through {dormant}"
            );
            let activity = view(fold, &dormant);
            assert!(activity.awaiting_input, "the view waits through {dormant}");
            assert_eq!(
                activity.state.as_deref(),
                Some("waiting_on_operator"),
                "{dormant}"
            );
        }
        // No wait: shown as such, from the session's status.
        let quiet = WaitFold::of([&published(5, "working"), &status(21, dormant.clone())]);
        let activity = view(&quiet, &dormant);
        assert!(!activity.awaiting_input);
        assert_eq!(
            activity.state.as_deref(),
            Some(dormant.to_string().as_str())
        );
        assert_eq!(activity.state_source.as_deref(), Some("session-status"));
        // A resume answers the wait, whatever the status says.
        let answered = SessionEvent::session_resumed(SessionDeliverer::Human, at(30));
        let fold = WaitFold::of(turn_end.iter().chain([&answered]));
        assert!(fold.waiting_in(Some(&dormant)).is_none(), "{dormant}");
    }
    // The wait shown after a published `ended` is the wait's own state:
    // its source, start and counts are those of the `waiting_on_operator`
    // publication, not of the `ended` one that followed it.
    let with_counts = |offset: u64, state: &str, source: &str, counts: &str| {
        SessionEvent::session_activity_observation(
            ah_agent_activity::STATE_EVENT,
            format!(
                r#"{{"state":"{state}","source":"{source}","since":{},"counts":{counts}}}"#,
                at(offset)
            ),
            at(offset),
        )
    };
    let waited_then_ended = WaitFold::of([
        &with_counts(
            9,
            "waiting_on_operator",
            "turn-end-hook",
            r#"{"watchers":1}"#,
        ),
        &parked(10),
        &with_counts(20, "ended", "claude-task-ledger", r#"{"watchers":0}"#),
    ]);
    for dormant in [SessionStatus::Stopped, SessionStatus::Interrupted] {
        let activity = view(&waited_then_ended, &dormant);
        assert_eq!(
            (
                activity.state.as_deref(),
                activity.state_source.as_deref(),
                activity.state_since,
                activity
                    .state_counts
                    .as_ref()
                    .and_then(|counts| counts.get("watchers").copied()),
            ),
            (
                Some("waiting_on_operator"),
                Some("turn-end-hook"),
                Some(at(9)),
                Some(1)
            ),
            "{dormant}"
        );
    }
    // Once a final status ends the wait, the `ended` publication is current.
    let activity = view(&waited_then_ended, &SessionStatus::Completed);
    assert_eq!(
        activity
            .state_counts
            .as_ref()
            .and_then(|counts| counts.get("watchers").copied()),
        Some(0)
    );

    // The statuses that end the session's work end the turn end's wait, in
    // both channels, and read `ended`.
    for ended in [
        SessionStatus::Completed,
        SessionStatus::Failed,
        SessionStatus::Cancelled,
        SessionStatus::Finished,
        SessionStatus::Reclaimed,
    ] {
        let fold = WaitFold::of(turn_end.iter().chain([&status(21, ended.clone())]));
        assert!(fold.waiting().is_none(), "{ended}");
        assert!(WaitFold::of(&turn_end).waiting_in(Some(&ended)).is_none());
        let activity = view(&WaitFold::of(&turn_end), &ended);
        assert!(!activity.awaiting_input, "{ended}");
        assert_eq!(activity.state.as_deref(), Some("ended"), "{ended}");
    }
}

/// NI-OD5: the state a wait shows through a published `ended` is its own
/// execution's. A resume starts a new execution, so the publication before
/// an earlier execution's `ended` (its source and counts) is not the new
/// wait's. And a recorder that published state, but nothing in this
/// execution before its `ended`, did publish: the park that holds the wait
/// came from its turn-end hook, so the source is `turn-end-hook`, never
/// `legacy-park` (which names a recorder that publishes no state), and no
/// counts are claimed, since the only ones are the `ended` publication's.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Session-Activity-States.md#a-stop-or-a-lost-execution-does-not-end-a-session
#[test]
fn test_ni_od5_a_wait_shows_its_own_executions_state_through_ended() {
    let published = |offset: u64, state: &str, counts: &str| {
        SessionEvent::session_activity_observation(
            ah_agent_activity::STATE_EVENT,
            format!(
                r#"{{"state":"{state}","source":"claude-task-ledger","since":{},"counts":{counts}}}"#,
                at(offset)
            ),
            at(offset),
        )
    };
    let view = |fold: &WaitFold, status: &SessionStatus| {
        let mut activity = ah_rest_api_contract::SessionActivity::default();
        fold.project(&mut activity, Some(status));
        activity
    };
    let resumed = SessionEvent::session_resumed(SessionDeliverer::Human, at(10));
    let execution_1 = [
        published(5, "working", r#"{"watchers":3}"#),
        published(8, "ended", r#"{"watchers":0}"#),
    ];
    let execution_2 = [parked(20), published(30, "ended", r#"{"watchers":0}"#)];
    let resumed_fold = WaitFold::of(execution_1.iter().chain([&resumed]).chain(execution_2.iter()));
    // `ended` is the only publication the recorder ever made.
    let only_ended = WaitFold::of(&execution_2);
    for (name, fold) in [("resumed", &resumed_fold), ("only-ended", &only_ended)] {
        for dormant in [SessionStatus::Stopped, SessionStatus::Interrupted] {
            let activity = view(fold, &dormant);
            assert_eq!(
                (
                    activity.awaiting_input,
                    activity.state.as_deref(),
                    activity.state_source.as_deref(),
                    activity.state_since,
                    activity.state_counts.clone(),
                ),
                (
                    true,
                    Some("waiting_on_operator"),
                    Some("turn-end-hook"),
                    Some(at(20)),
                    None,
                ),
                "{name}, {dormant}"
            );
        }
    }
}

/// Each park starts a wait at its time, each release ends it, and a wait
/// keeps its start while later reports make it more specific.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#inbox-items
#[test]
fn test_wait_fold_parks_and_releases() {
    // An ended turn.
    let fold = WaitFold::of(&[parked(10)]);
    let waiting = fold.waiting().expect("waits");
    assert_eq!(
        (waiting.kind, waiting.since, waiting.question.clone()),
        (Kind::EndedTurn, time(10), None)
    );
    assert_eq!(waiting.item_id("s1"), format!("s1@{}", at(10)));

    // A question, whichever of the pair is reported first; the wait starts
    // at the first and carries the question's text.
    for events in [
        vec![question(20, "Rebase?"), parked(21)],
        vec![parked(20), question(21, "Rebase?")],
    ] {
        let fold = WaitFold::of(&events);
        let waiting = fold.waiting().expect("waits");
        assert_eq!(waiting.kind, Kind::BlockedQuestion);
        assert_eq!(waiting.since, time(20));
        assert_eq!(waiting.question.as_deref(), Some("Rebase?"));
    }

    // Delivered out of time order (the later-stamped report first, as two
    // live sources can), the wait still starts at the earlier report: the
    // same item as a history replay in time order gives.
    let out_of_order = WaitFold::of(&[parked(21), question(20, "Rebase?")]);
    assert_eq!(out_of_order.waiting().map(|w| w.since), Some(time(20)));
    assert_eq!(
        out_of_order.waiting().map(|w| w.item_id("s1")),
        WaitFold::of(&[question(20, "Rebase?"), parked(21)])
            .waiting()
            .map(|w| w.item_id("s1"))
    );

    // The refinement event: a pending question; a turn end does not
    // downgrade a question.
    let refined =
        SessionEvent::session_awaiting_input_kind("r", AwaitingInputKind::QuestionPending, at(31));
    assert_eq!(
        WaitFold::of(&[parked(30), refined]).waiting().map(|w| w.kind),
        Some(Kind::BlockedQuestion)
    );
    let turn_end =
        SessionEvent::session_awaiting_input_kind("r", AwaitingInputKind::TurnEnded, at(32));
    assert_eq!(
        WaitFold::of(&[question(30, "?"), turn_end]).waiting().map(|w| w.kind),
        Some(Kind::BlockedQuestion)
    );

    // A login request.
    let login = SessionEvent::login_required("l-1", "anthropic", "cli", at(40));
    assert_eq!(
        WaitFold::of(&[parked(40), login]).waiting().map(|w| w.kind),
        Some(Kind::LoginRequest)
    );

    // An approval request (APR-AREQ1): its own kind, the step's summary as
    // the item's text, and released like any park, by the decision's delivery.
    let approval = SessionEvent::approval_required(
        "a-1",
        "publication.approve",
        "Send an introduction to a new counterparty",
        at(45),
    );
    assert!(WaitFold::is_relevant(&approval));
    assert!(WaitFold::parks(&approval));
    let waiting = WaitFold::of(&[parked(45), approval.clone()]);
    assert_eq!(
        waiting.waiting().map(|w| w.kind),
        Some(Kind::ApprovalRequest)
    );
    assert_eq!(
        waiting.waiting().and_then(|w| w.question.clone()).as_deref(),
        Some("Send an introduction to a new counterparty")
    );
    let decided = SessionEvent::session_resumed(SessionDeliverer::System, at(46));
    assert_eq!(
        WaitFold::of(&[parked(45), approval, decided]).waiting(),
        None
    );

    // Released by a resume, user input, a tool call or a terminal status;
    // a non-terminal status changes nothing.
    let resumed = SessionEvent::session_resumed(SessionDeliverer::Human, at(51));
    assert_eq!(WaitFold::of(&[parked(50), resumed]).waiting(), None);
    let input = SessionEvent::user_input("go on".to_string(), "text", None, None, at(51));
    assert_eq!(
        WaitFold::of(&[parked(50), input]).waiting(),
        None,
        "user input"
    );
    let tool = SessionEvent::tool_use(
        "Bash".to_string(),
        "ls".to_string(),
        "t-1".to_string(),
        ah_rest_api_contract::SessionToolStatus::Started,
        at(51),
    );
    assert_eq!(
        WaitFold::of(&[parked(50), tool]).waiting(),
        None,
        "a tool call"
    );
    assert_eq!(
        WaitFold::of(&[parked(50), status(51, SessionStatus::Completed)]).waiting(),
        None
    );
    assert_eq!(
        WaitFold::of(&[parked(50), status(51, SessionStatus::Failed)]).waiting(),
        None
    );
    assert!(
        WaitFold::of(&[parked(50), status(51, SessionStatus::Running)])
            .waiting()
            .is_some()
    );
    // A session that stops (goes dormant) on a question stays in the inbox:
    // answering resumes it (Agent-Question-Automation, inbox-on-stop).
    let stopped = WaitFold::of(&[question(50, "?"), status(51, SessionStatus::Stopped)]);
    assert_eq!(
        stopped.waiting().map(|w| w.kind),
        Some(Kind::BlockedQuestion)
    );
    assert!(WaitFold::is_relevant(&status(51, SessionStatus::Completed)));
    assert!(WaitFold::is_relevant(&status(51, SessionStatus::Stopped)));
    assert!(WaitFold::is_relevant(&status(
        51,
        SessionStatus::Interrupted
    )));

    // A second wait after a release starts at its own time (a new item).
    let resumed = SessionEvent::session_resumed(SessionDeliverer::Human, at(61));
    let fold = WaitFold::of(&[parked(60), resumed, parked(70)]);
    assert_eq!(fold.waiting().map(|w| w.since), Some(time(70)));

    // Replaying the last events again, as a hydration racing a live event
    // does, leaves the state as it was.
    let events = [parked(80), question(81, "?")];
    let mut fold = WaitFold::of(&events);
    for event in &events {
        fold.apply(event);
    }
    assert_eq!(fold, WaitFold::of(&events));
}

/// Events seen before a session is hydrated are applied after its history,
/// and a hydrated session follows live events.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#inbox-items
#[tokio::test]
async fn test_inbox_tracker_hydrates_then_follows_live_events() {
    // An unwired tracker (no store reports to it) keeps nothing: each read
    // folds the history it is handed.
    let unwired = InboxTracker::default();
    assert!(unwired.waiting("s0", || async { vec![parked(5)] }).await.is_some());
    assert_eq!(
        unwired.waiting("s0", || async { Vec::new() }).await,
        None,
        "re-read, not cached"
    );
    assert!(unwired.waiting_sessions().is_empty());

    // A tracker a store reports to (as `watch_store` marks it).
    let tracker = InboxTracker::default();
    tracker.watching.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(tracker.needs_history("s1"));
    // Before any read and with no load in flight nothing is kept: the
    // history the first read loads holds the event.
    tracker.observe("s0", &parked(1));
    assert!(tracker.sessions.lock().expect("lock").get("s0").is_none());
    // A resume arrives while the history (which ends with the park) is
    // being loaded and was read before it: the session does not wait.
    let racing = tracker.clone();
    let waiting = tracker
        .waiting("s1", || async move {
            racing.observe(
                "s1",
                &SessionEvent::session_resumed(SessionDeliverer::Human, at(11)),
            );
            vec![parked(10)]
        })
        .await;
    assert_eq!(
        waiting, None,
        "the buffered resume is applied after the history"
    );
    assert!(!tracker.needs_history("s1"));

    // Hydrated: the next park is applied at once, and the history is not
    // loaded again.
    tracker.observe("s1", &parked(20));
    let waiting = tracker.waiting("s1", || async { panic!("hydrated once") }).await;
    assert_eq!(waiting.map(|w| w.since), Some(time(20)));
    assert_eq!(tracker.waiting_sessions().len(), 1);

    // Events that cannot change the fold are not buffered.
    tracker.observe("s2", &SessionEvent::status(SessionStatus::Running, at(1)));
    assert!(tracker.sessions.lock().expect("lock").get("s2").is_none());
}

/// The `[inbox]` keys resolve to the selector's options; a malformed value
/// is refused naming its key.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#configuration
#[test]
fn test_inbox_settings_resolve_from_config() {
    let defaults = InboxSettings::from_config(&InboxConfig::default()).expect("defaults");
    assert_eq!(defaults, InboxSettings::default());
    assert_eq!(
        defaults.selector.recency_window,
        Some(Duration::from_secs(600))
    );
    assert_eq!(defaults.notify_before, None);

    let config = InboxConfig {
        cache_boost: Some(false),
        boost_threshold: Some(1000),
        local_boost_threshold: Some("30s".into()),
        recency_window: Some("off".into()),
        reach_margin: Some("2m".into()),
        notify_before: Some("90s".into()),
        ..InboxConfig::default()
    };
    let settings = InboxSettings::from_config(&config).expect("valid");
    assert!(!settings.selector.cache_boost);
    assert_eq!(settings.selector.boost_threshold, 1000);
    assert_eq!(
        settings.selector.local_boost_threshold,
        Duration::from_secs(30)
    );
    assert_eq!(settings.selector.recency_window, None);
    assert_eq!(settings.selector.reach_margin, ReachMargin::Fixed(120));
    assert_eq!(settings.notify_before, Some(Duration::from_secs(90)));
    let auto = InboxConfig {
        reach_margin: Some("auto".into()),
        ..InboxConfig::default()
    };
    assert_eq!(
        InboxSettings::from_config(&auto).expect("auto").selector.reach_margin,
        ReachMargin::Auto
    );

    for (config, key) in [
        (
            InboxConfig {
                recency_window: Some("10 minutes".into()),
                ..InboxConfig::default()
            },
            "recency-window",
        ),
        (
            InboxConfig {
                reach_margin: Some("soon".into()),
                ..InboxConfig::default()
            },
            "reach-margin",
        ),
        (
            InboxConfig {
                notify_before: Some("-1m".into()),
                ..InboxConfig::default()
            },
            "notify-before",
        ),
        (
            InboxConfig {
                local_boost_threshold: Some("off".into()),
                ..InboxConfig::default()
            },
            "local-boost-threshold",
        ),
    ] {
        let error = InboxSettings::from_config(&config).expect_err("malformed");
        assert_eq!(error.key, key);
        assert!(
            error.to_string().starts_with(&format!("invalid inbox.{key} = ")),
            "{error}"
        );
    }
}

/// An item's title is the session's description, else its prompt's title;
/// a placeholder prompt (the "Unknown task" a session without a task row
/// reads back, or a launcher's "claude session") is no title at all, so the
/// clients fall back to the agent, host and short id instead of showing it.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#navigation
#[test]
fn test_inbox_title_skips_placeholder_prompts() {
    assert_eq!(
        inbox_title(Some("Fix the parser"), "Unknown task", false).as_deref(),
        Some("Fix the parser")
    );
    assert_eq!(
        inbox_title(None, "Fix the flaky test in ah-tui", false).as_deref(),
        Some("Fix the flaky test in ah-tui")
    );
    for placeholder in [
        "Unknown task",
        "",
        "  ",
        "claude session",
        "ah codex: codex session",
    ] {
        assert_eq!(
            inbox_title(None, placeholder, false),
            None,
            "{placeholder:?}"
        );
        assert_eq!(
            inbox_title(Some(placeholder), "Unknown task", false),
            None,
            "{placeholder:?}"
        );
    }
    assert_eq!(
        inbox_title(None, "Fix the parser", true),
        None,
        "a withheld prompt is not shown"
    );
}

/// A wire item for the merge tests: `id` on its server, at `priority`,
/// boosted until `boost_until` (seconds after T0) when given, entered at
/// `entered` seconds.
fn wire(id: &str, priority: SessionPriority, boost_until: Option<u64>, entered: u64) -> InboxItem {
    InboxItem {
        id: id.to_string(),
        kind: InboxItemKind::EndedTurn,
        session: InboxSessionSummary {
            id: id.to_string(),
            title: None,
            host: None,
            agent: ah_domain_types::AgentSoftware::Claude,
            status: SessionStatus::Stopped,
            handle: None,
            label: String::new(),
        },
        priority,
        effective_priority: priority,
        boost: boost_until.map(|until| InboxBoost {
            reason: InboxBoostReason::Recent,
            reasons: vec![InboxBoostReason::Recent],
            deadline: Some(time(until)),
        }),
        position: 0,
        explanation: String::new(),
        entered_at: time(entered),
        question: None,
        cache_warmth: None,
        budget: None,
        server: None,
    }
}

fn served(items: Vec<InboxItem>, next_change: Option<u64>) -> InboxResponse {
    InboxResponse {
        items,
        generated_at: time(0),
        next_change_at: next_change.map(time),
        degraded: Vec::new(),
    }
}

fn merged_ids(inbox: &InboxResponse) -> Vec<String> {
    inbox
        .items
        .iter()
        .map(|item| match &item.server {
            Some(server) => format!("{server}:{}", item.id),
            None => item.id.clone(),
        })
        .collect()
}

/// The fleet merge takes the best of the servers' first items by the rules
/// the items show, keeps each server's own order, tags and renumbers the
/// items, takes the earliest next change, and lists an unreachable server
/// as degraded instead of dropping it silently.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#a-fleets-inbox-through-the-local-daemon
#[test]
fn test_fleet_inbox_merge_order() {
    use SessionPriority::{High, Low, Normal, Urgent};

    // Rules 1-4 across servers: a hub's high item before a local normal one;
    // boosted before not, the earlier boost deadline first.
    let local = served(
        vec![
            wire("l-boost-late", Normal, Some(900), 10),
            wire("l-plain", Normal, None, 1),
        ],
        Some(900),
    );
    let hub = served(
        vec![
            wire("h-urgent", Urgent, None, 50),
            wire("h-boost-soon", Normal, Some(300), 20),
            wire("h-low", Low, None, 0),
        ],
        Some(300),
    );
    let inbox = merge_fleet_inboxes(local, vec![("hub".to_string(), Ok(hub))]);
    assert_eq!(
        merged_ids(&inbox),
        [
            "hub:h-urgent",
            "hub:h-boost-soon",
            "l-boost-late",
            "l-plain",
            "hub:h-low"
        ]
    );
    let positions: Vec<u32> = inbox.items.iter().map(|item| item.position).collect();
    assert_eq!(
        positions,
        [1, 2, 3, 4, 5],
        "renumbered over the merged list"
    );
    assert_eq!(
        inbox.next_change_at,
        Some(time(300)),
        "the earliest of the servers'"
    );
    assert!(inbox.degraded.is_empty());

    // Each server's own order stands where the items look alike: a1 before
    // a2 on server a (its stake), although a2 is older. b sits between them
    // by age; a comparator mixing "server order" with "older first" could
    // loop here, the merge of first items cannot.
    let a = served(
        vec![wire("a1", High, None, 30), wire("a2", High, None, 10)],
        None,
    );
    let b = served(vec![wire("b", High, None, 20)], None);
    let inbox = merge_fleet_inboxes(
        served(Vec::new(), None),
        vec![("b".to_string(), Ok(b)), ("a".to_string(), Ok(a))],
    );
    assert_eq!(merged_ids(&inbox), ["b:b", "a:a1", "a:a2"]);

    // Ties go to the local item, then to servers by name.
    let tie = || served(vec![wire("t", Normal, None, 5)], None);
    let inbox = merge_fleet_inboxes(
        tie(),
        vec![
            ("zeta".to_string(), Ok(tie())),
            ("alpha".to_string(), Ok(tie())),
        ],
    );
    assert_eq!(merged_ids(&inbox), ["t", "alpha:t", "zeta:t"]);

    // An unreachable server is degraded; the local items are served.
    let inbox = merge_fleet_inboxes(
        tie(),
        vec![(
            "hub".to_string(),
            Err("not reachable now: connecting".to_string()),
        )],
    );
    assert_eq!(merged_ids(&inbox), ["t"]);
    assert_eq!(
        inbox.degraded,
        [InboxDegradedServer {
            server: "hub".to_string(),
            reason: "not reachable now: connecting".to_string()
        }]
    );
}

/// A budget trip at `at(offset)` plus `extra_ms`.
fn budget_trip(offset: u64, extra_ms: u64) -> SessionEvent {
    SessionEvent::BudgetCircuitBreakerTripped(
        ah_rest_api_contract::SessionBudgetCircuitBreakerTrippedEvent::new(
            "campaign",
            "per_campaign",
            "usd",
            10_000_000,
            10_040_000,
            100,
            at(offset) + extra_ms,
        ),
    )
}

/// A budget pause (`specs/Spend-Circuit-Breakers.md` § "Graceful Pause") is
/// what the session waits on from its trip, with the trip's metadata and
/// millisecond start. The in-flight turn's tool calls, the recorder's
/// published `working` state and a stop do not release it; a budget approval
/// does, and so does a resume. A second trip keeps the first's start.
#[test]
fn test_a_budget_pause_holds_until_an_approval_or_a_resume() {
    let tool = SessionEvent::tool_use(
        "Bash".to_string(),
        "ls".to_string(),
        "toolu_1".to_string(),
        ah_rest_api_contract::SessionToolStatus::Started,
        at(11),
    );
    let working = SessionEvent::SessionActivityObservation(
        ah_rest_api_contract::SessionActivityObservationEvent {
            name: ah_agent_activity::STATE_EVENT.as_bytes().to_vec(),
            payload: br#"{"state":"working"}"#.to_vec(),
            timestamp: at(12),
        },
    );
    let stopped = SessionEvent::status(ah_rest_api_contract::SessionStatus::Stopped, at(13));
    let events = vec![
        budget_trip(10, 250),
        tool,
        working,
        stopped,
        budget_trip(14, 0),
    ];
    let fold = WaitFold::of(&events);
    let waiting = fold.waiting().expect("the pause holds");
    assert_eq!(waiting.kind, Kind::BudgetApprovalRequired);
    assert_eq!(
        waiting.since,
        DateTime::from_timestamp_millis(i64::try_from(at(10) + 250).expect("time")).expect("time")
    );
    let pause = waiting.budget.as_ref().expect("the pause metadata");
    assert_eq!(
        (pause.limit_value, pause.spent_value),
        (10_000_000, 10_040_000)
    );
    assert_eq!(pause.tripped_at_ms, at(10) + 250);

    let approved = SessionEvent::BudgetOverrideApproved(
        ah_rest_api_contract::SessionBudgetOverrideApprovedEvent {
            override_id: b"ovr-1".to_vec(),
            scope: b"campaign".to_vec(),
            window: b"per_campaign".to_vec(),
            unit: b"usd".to_vec(),
            delta: 2_540_000,
            new_limit: 12_540_000,
            approved_by: b"zahary".to_vec(),
            reason: Vec::new(),
            timestamp: at(20) / 1000,
        },
    );
    let mut released = events.clone();
    released.push(approved);
    assert!(
        WaitFold::of(&released).waiting().is_none(),
        "an approval releases it"
    );
    let mut resumed = events;
    resumed.push(SessionEvent::session_resumed(
        SessionDeliverer::Human,
        at(20),
    ));
    assert!(
        WaitFold::of(&resumed).waiting().is_none(),
        "a resume releases it"
    );
    // A cancellation dismisses it, as it dismisses every wait.
    let cancelled = WaitFold::of(&[budget_trip(10, 0)]);
    assert!(
        cancelled
            .waiting_in(Some(&ah_rest_api_contract::SessionStatus::Cancelled))
            .is_none()
    );
}

// ---------------------------------------------------------------------------
// A cold inbox (issues/2026-11-17-the-hub-inbox-is-empty-until-its-first-read-hydrates-every-session.org)

/// A store-backed session created on `state`, recorded as running and then
/// parked by a recorder that publishes no state (`legacy-park`, as a direct
/// `ai --ah-lite` session's recorder does): its wait is known only from the
/// park.
async fn parked_store_session(
    state: &AppState,
    writer: &crate::ahr_events::AhrEventWriterRegistry,
    prompt: &str,
) -> String {
    let request: ah_rest_api_contract::CreateTaskRequest =
        serde_json::from_value(serde_json::json!({
            "prompt": prompt,
            "repo": {"mode": "none"},
            "runtime": {"type": "local"},
            "output": {"format": "text", "flavor": "native"},
            "agents": [{
                "agent": {"software": "claude", "version": "latest"},
                "model": "test-model",
                "count": 1,
            }],
        }))
        .expect("a minimal task request");
    let id = state
        .session_store
        .create_session(&request)
        .await
        .expect("create a store-backed session")
        .pop()
        .expect("one session");
    for event in [status(1, SessionStatus::Running), parked(10)] {
        writer.write_event(&id, &event, 0).expect("write recording event");
    }
    writer.flush_session(&id);
    id
}

/// A single-user state over `recordings_dir`. Its inbox tracker is unwired
/// (the mock dependencies' store takes no observers), so each read folds the
/// session's history.
async fn single_user_state(recordings_dir: &std::path::Path) -> AppState {
    crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig {
        recordings_dir: Some(recordings_dir.to_path_buf()),
        deployment_mode: crate::config::DeploymentMode::SingleUser,
        ..Default::default()
    })
    .await
    .expect("mock dependencies")
    .into_state()
}

/// Two reads that find one session cold load its history once between them:
/// the second waits for the first's hydration instead of decoding the same
/// recording again. Two overlapping cold reads of the hub's inbox (the WebUI
/// and the CLI) each decoded every recording, so each took longer than one
/// read alone (276 s and 11.5 min, 2026-11-17).
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#how-the-server-serves-it
#[tokio::test]
async fn test_two_cold_reads_hydrate_a_session_once() {
    let tracker = InboxTracker::default();
    tracker.watching.store(true, std::sync::atomic::Ordering::SeqCst);
    let loads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (release, released) = tokio::sync::oneshot::channel::<()>();

    let first = {
        let tracker = tracker.clone();
        let loads = Arc::clone(&loads);
        tokio::spawn(async move {
            tracker
                .waiting("s1", || async move {
                    loads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    released.await.expect("released");
                    vec![parked(10)]
                })
                .await
        })
    };
    // The first read is loading.
    while loads.load(std::sync::atomic::Ordering::SeqCst) == 0 {
        tokio::task::yield_now().await;
    }
    let second = {
        let tracker = tracker.clone();
        let loads = Arc::clone(&loads);
        tokio::spawn(async move {
            tracker
                .waiting("s1", || async move {
                    loads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    vec![parked(10)]
                })
                .await
        })
    };
    // Give the second read every chance to start a load of its own.
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        loads.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the second read waits for the first's load"
    );
    release.send(()).expect("the first read waits");
    let first = first.await.expect("first read");
    let second = second.await.expect("second read");
    assert_eq!(first.as_ref().map(|w| w.since), Some(time(10)));
    assert_eq!(second, first, "both read the one hydration");
    assert_eq!(loads.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(!tracker.needs_history("s1"));

    // A read cancelled mid-load leaves the session cold: the next read
    // loads it.
    let (_never, pending) = tokio::sync::oneshot::channel::<()>();
    let cancelled = {
        let tracker = tracker.clone();
        tokio::spawn(async move {
            tracker
                .waiting("s2", || async move {
                    let _ = pending.await;
                    vec![parked(20)]
                })
                .await
        })
    };
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    cancelled.abort();
    let _ = cancelled.await;
    assert!(
        tracker.needs_history("s2"),
        "a cancelled load hydrates nothing"
    );
    assert_eq!(
        tracker.sessions.lock().expect("lock").get("s2").map(|t| t.loading),
        Some(0),
        "a cancelled load withdraws its announcement"
    );
    let waiting = tokio::time::timeout(
        Duration::from_secs(10),
        tracker.waiting("s2", || async { vec![parked(20)] }),
    )
    .await
    .expect("the cancelled read's gate is released");
    assert_eq!(waiting.map(|w| w.since), Some(time(20)));
}

/// A store-backed session whose wait is known only from its park
/// (`legacy-park`, as the hub's direct sessions are: the recorder publishes no
/// state) is an inbox item: the inbox reads the park from its recording
/// (`issues/2026-11-17-the-hub-inbox-is-empty-until-its-first-read-hydrates-every-session.org`
/// ruled out its dropping such sessions).
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#how-the-server-serves-it
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_a_legacy_park_store_session_is_an_inbox_item() {
    let temp = tempfile::TempDir::new().expect("recordings tempdir");
    let recordings_dir = temp.path().join("recordings");
    let state = single_user_state(&recordings_dir).await;
    let writer = crate::ahr_events::AhrEventWriterRegistry::new(
        recordings_dir.clone(),
        ah_core::EventStoragePolicy::AhrOnly,
    );
    let id = parked_store_session(&state, &writer, "parked direct session").await;
    crate::recording_summaries::catch_up(&state).await.expect("recording summaries");
    let inbox = inbox_for(
        &state,
        &FilterQuery::default(),
        ah_local_db::DEFAULT_TENANT_ID,
        None,
        true,
    )
    .await
    .expect("inbox");
    let items = inbox.items.iter().map(|item| item.session.id.as_str()).collect::<Vec<_>>();
    assert_eq!(items, vec![id.as_str()], "the park is an item");
    assert_eq!(inbox.items[0].id, format!("{id}@{}", at(10)));
}
