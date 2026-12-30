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
//!
//! The tests of the persisted wait state (milestone M16, at the end) mock
//! nothing: they run a real single-user server (`DefaultServerDependencies`)
//! over a temporary SQLite database, because the in-memory store keeps no
//! wait-state rows and a server over it reads each session's wait as before
//! the rows existed.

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
        inbox
            .items
            .into_iter()
            .map(|item| item.session.expect("a session item").id)
            .collect::<Vec<_>>()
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
        inbox
            .items
            .into_iter()
            .map(|item| item.session.expect("a session item").id)
            .collect::<Vec<_>>()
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
    let recorded = inbox
        .items
        .iter()
        .filter(|item| item.session.as_ref().expect("a session item").id == recording_only)
        .count();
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

/// `serverOrigin` is the catalog entry's base URL: scheme, host, port and any
/// path prefix, with no userinfo, query, fragment or trailing `/`
/// (`specs/REST-Service/API.md` § Inbox). A URL a browser could not open (not
/// `http`/`https`, no host, unparseable) gives none, rather than a link that
/// leads nowhere.
#[test]
fn server_origin_is_the_catalog_base_url() {
    for (url, origin) in [
        ("https://hub.example", Some("https://hub.example")),
        ("https://hub.example/", Some("https://hub.example")),
        ("http://10.0.0.5:8080", Some("http://10.0.0.5:8080")),
        ("https://h.example/ah/", Some("https://h.example/ah")),
        ("https://h.example/a/b", Some("https://h.example/a/b")),
        (
            "https://user:secret@h.example/ah?token=t#frag",
            Some("https://h.example/ah"),
        ),
        ("HTTPS://Hub.Example:443/", Some("https://hub.example")),
        ("ftp://h.example", None),
        ("unix:/run/ah.sock", None),
        ("not a url", None),
        ("", None),
    ] {
        assert_eq!(server_origin(url).as_deref(), origin, "{url:?}");
    }
}

/// A wire item for the merge tests: `id` on its server, at `priority`,
/// boosted until `boost_until` (seconds after T0) when given, entered at
/// `entered` seconds.
fn wire(id: &str, priority: SessionPriority, boost_until: Option<u64>, entered: u64) -> InboxItem {
    InboxItem {
        id: id.to_string(),
        kind: InboxItemKind::EndedTurn,
        session: Some(InboxSessionSummary {
            id: id.to_string(),
            title: None,
            host: None,
            agent: ah_domain_types::AgentSoftware::Claude,
            status: SessionStatus::Stopped,
            handle: None,
            label: String::new(),
        }),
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
        server_origin: None,
        task_id: None,
        task_title: None,
        request_id: None,
        manager: None,
        manager_role: None,
        manager_composing: None,
        security: None,
        areq: None,
        command: None,
        call: None,
        note: None,
        last_message: None,
        manager_disposition: None,
        blocking_live: false,
        question_payload: None,
        rotation: None,
        tags: Vec::new(),
    }
}

fn served(items: Vec<InboxItem>, next_change: Option<u64>) -> InboxResponse {
    InboxResponse {
        items,
        generated_at: time(0),
        next_change_at: next_change.map(time),
        degraded: Vec::new(),
        backfill: None,
        unknown: 0,
        cursor: None,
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
            timestamp: at(20),
        },
    );
    let events_len = events.len();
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
    // A release when no cap blocks (`specs/Spend-Circuit-Breakers.md`
    // § "Release when no cap blocks") releases it too, before the system's
    // resume that follows it: a release into a session with no live
    // process records no resume of its own.
    let mut expired = released.clone();
    expired.truncate(events_len);
    expired.push(SessionEvent::BudgetConstraintExpired(
        ah_rest_api_contract::SessionBudgetConstraintExpiredEvent {
            scope: b"campaign".to_vec(),
            window: b"per_campaign".to_vec(),
            unit: b"usd".to_vec(),
            timestamp: at(20),
        },
    ));
    assert!(
        WaitFold::of(&expired).waiting().is_none(),
        "a release when no cap blocks releases it"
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
    let items = inbox
        .items
        .iter()
        .map(|item| item.session.as_ref().expect("a session item").id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(items, vec![id.as_str()], "the park is an item");
    assert_eq!(inbox.items[0].id, format!("{id}@{}", at(10)));
}

// ---------------------------------------------------------------------------
// The persisted wait state (milestone M16): every reader copies one row
//
// These tests run a real single-user server (`DefaultServerDependencies`,
// the production wiring) over a temporary SQLite database, with or without a
// recordings directory: the rows are written by the production paths (the
// session store's append hook, the recording-summary maintainer, the
// backfill) and read by the production handlers. Nothing is mocked: the
// in-memory store keeps no rows, which is exactly what is under test.

/// A real single-user server over `dir`, with a recordings directory when
/// `recordings`, and its background tasks' abort handles.
async fn wait_state_server(
    dir: &std::path::Path,
    recordings: bool,
) -> (AppState, Vec<tokio::task::AbortHandle>) {
    let config = crate::ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind address"),
        database_path: dir.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: recordings.then(|| dir.join("recordings")),
        ..crate::ServerConfig::default()
    };
    let (state, aborts) = crate::dependencies::DefaultServerDependencies::new_read_only(config)
        .await
        .expect("server state")
        .into_state_with_abort_handles();
    assert!(
        crate::wait_state::rows_kept(&state),
        "a single-user server keeps the rows"
    );
    (state, aborts)
}

fn stop_background(aborts: Vec<tokio::task::AbortHandle>) {
    for abort in aborts {
        abort.abort();
    }
}

/// Register `id` as a direct session in `status`: a store session, born with
/// its live row.
async fn register_session(state: &AppState, id: &str, status: SessionStatus) {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        ah_rest_api_contract::DIRECT_SESSION_ORIGIN_HEADER,
        axum::http::HeaderValue::from_static("wait-state-agreement-device"),
    );
    crate::handlers::direct_sessions::register_direct_session(
        axum::Extension(ah_local_db::TenantContext::default()),
        None,
        axum::extract::State(state.clone()),
        axum::extract::Path(id.to_string()),
        headers,
        axum::Json(ah_rest_api_contract::DirectSessionRegistration {
            agent: Some("claude-code".to_string()),
            ..ah_rest_api_contract::DirectSessionRegistration::bare(status)
        }),
    )
    .await
    .unwrap_or_else(|refusal| panic!("registration of {id} refused: {}", refusal.status()));
}

async fn wait_row(state: &AppState, id: &str) -> Option<ah_local_db::SessionWaitStateRecord> {
    ah_local_db::SessionWaitStateStore::get(state.db.pool(), id)
        .await
        .expect("read the row")
}

/// What the list, the detail and the inbox say of one session's wait.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Views {
    list: (bool, Option<String>),
    detail: (bool, Option<String>),
    /// What opened the wait (`awaiting_input_source`), as the list shows it;
    /// the detail's is asserted equal.
    source: Option<String>,
    /// The inbox item's kind (snake case) and id, if the session is one.
    item: Option<(String, String)>,
}

/// Read `ids` through `GET /api/v1/sessions`, `GET /api/v1/sessions/{id}` and
/// `GET /api/v1/inbox`, and assert they agree on each: the list and the
/// detail show the same `awaiting_input` and `state`, the session is an inbox
/// item exactly when it awaits input, and the item's kind and id are its
/// row's. Returns each session's views and the inbox read.
async fn agreeing_views(state: &AppState, ids: &[&str]) -> (HashMap<String, Views>, InboxResponse) {
    let tenant = ah_local_db::TenantContext::default();
    let listed = crate::handlers::sessions::list_sessions(
        axum::Extension(tenant.clone()),
        axum::Extension(ah_local_db::TeamContext::new(tenant.clone(), None)),
        axum::extract::State(state.clone()),
        axum::extract::Query(FilterQuery::default()),
        axum::http::Extensions::new(),
    )
    .await
    .expect("the list")
    .0;
    let inbox = inbox_for(
        state,
        &FilterQuery::default(),
        ah_local_db::DEFAULT_TENANT_ID,
        None,
        true,
    )
    .await
    .expect("the inbox");
    let mut views = HashMap::new();
    for id in ids {
        let in_list = listed
            .items
            .iter()
            .find(|session| session.id == *id)
            .unwrap_or_else(|| panic!("{id} is listed"));
        let detail = crate::handlers::sessions::get_session(
            axum::Extension(tenant.clone()),
            axum::extract::State(state.clone()),
            axum::extract::Path(id.to_string()),
        )
        .await
        .unwrap_or_else(|_| panic!("{id} reads back"))
        .0
        .session;
        let item = inbox
            .items
            .iter()
            .find(|item| item.session.as_ref().expect("a session item").id == *id)
            .map(|item| {
                let kind = serde_json::to_value(item.kind)
                    .expect("kind")
                    .as_str()
                    .expect("a kind is a string")
                    .to_string();
                (kind, item.id.clone())
            });
        let view = Views {
            list: (
                in_list.activity.awaiting_input,
                in_list.activity.state.clone(),
            ),
            detail: (
                detail.activity.awaiting_input,
                detail.activity.state.clone(),
            ),
            source: in_list.activity.awaiting_input_source.clone(),
            item,
        };
        assert_eq!(
            view.list, view.detail,
            "{id}: the list and the detail agree"
        );
        assert_eq!(
            view.source, detail.activity.awaiting_input_source,
            "{id}: the list and the detail agree on what opened the wait"
        );
        assert_eq!(
            view.item.is_some(),
            view.list.0,
            "{id}: an inbox item exactly when it awaits input ({view:?})"
        );
        if let Some((kind, item_id)) = &view.item {
            let row = wait_row(state, id).await.expect("an item has its row");
            let waiting = crate::wait_state::waiting_of(&row).expect("its row waits");
            assert_eq!(
                Some(kind),
                row.kind.as_ref(),
                "{id}: the item's kind is its row's"
            );
            assert_eq!(
                item_id,
                &waiting.item_id(id),
                "{id}: the item's id is its row's wait"
            );
        }
        views.insert(id.to_string(), view);
    }
    (views, inbox)
}

/// M16: the list, the detail and the inbox give the same `awaiting_input`,
/// `awaiting_input_source`, `state`, kind and item id on every fixture,
/// because all three copy the session's persisted row:
///
/// * a park and a park released by a resume, both appended by the store
///   (mirrored into the recording and folded by the maintainer);
/// * a login wait, whose source is a request no answer resolves;
/// * a park recorded by a recording alone (no store row);
/// * a session whose `sessions.status` (`completed`, written outside the
///   store) differs from its recording's newer `running`: the list adopts the
///   recording's status for the session, but the wait is the row's, projected
///   with the session's status;
/// * a session with no row (`unknown`, no item, counted by the inbox);
/// * a row of an older fold version, read as it is, then refolded by the
///   backfill.
///
/// @tag inbox-prioritization
/// @tag integration
/// @spec specs/Session-Activity-States.md#the-wait-state-is-kept-per-session
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_list_detail_and_inbox_agree_on_every_wait_fixture() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (state, aborts) = wait_state_server(dir.path(), true).await;
    // The test drives the backfill itself.
    stop_background(aborts);
    let store = &state.session_store;

    register_session(&state, "agree-store-park", SessionStatus::Running).await;
    store
        .add_session_event("agree-store-park", question(1, "Which branch?"))
        .await
        .expect("park");

    register_session(&state, "agree-store-release", SessionStatus::Running).await;
    for event in [
        parked(1),
        SessionEvent::session_resumed(SessionDeliverer::Human, at(2)),
    ] {
        store.add_session_event("agree-store-release", event).await.expect("event");
    }

    let writers = state.ahr_event_writers.clone().expect("a recordings registry");
    for event in [status(1, SessionStatus::Running), parked(10)] {
        writers
            .write_event("agree-recording-only", &event, 0)
            .expect("write the recording");
    }
    writers.flush_session("agree-recording-only");

    // The recording says `running` after the row's end: the list adopts it
    // for the session's status.
    register_session(&state, "agree-status-mismatch", SessionStatus::Running).await;
    for event in [status(0, SessionStatus::Running), parked(1)] {
        store.add_session_event("agree-status-mismatch", event).await.expect("event");
    }

    register_session(&state, "agree-unknown", SessionStatus::Running).await;
    store.add_session_event("agree-unknown", parked(1)).await.expect("park");

    // A login names its request, but no answer resolves it, so the row's
    // `request_id` stays empty: the wait's source is kept apart.
    register_session(&state, "agree-login", SessionStatus::Running).await;
    store
        .add_session_event(
            "agree-login",
            SessionEvent::login_required("login-req-1", "anthropic", "cli", at(1)),
        )
        .await
        .expect("login");

    register_session(&state, "agree-old-fold", SessionStatus::Running).await;
    store
        .add_session_event("agree-old-fold", question(1, "Ship it?"))
        .await
        .expect("park");

    crate::recording_summaries::catch_up(&state).await.expect("fold the recordings");
    let pool = state.db.pool();
    // Written outside the store, as the daemon's recorder writes a status:
    // the row is caught up by the readers.
    sqlx::query(
        "UPDATE sessions SET status = 'completed', ended_at = '2020-01-01T00:00:00Z' \
         WHERE id = 'agree-status-mismatch'",
    )
    .execute(pool)
    .await
    .expect("end the session outside the store");
    // A session from before the rows existed.
    ah_local_db::SessionWaitStateStore::delete(pool, "agree-unknown")
        .await
        .expect("forget the row");
    // A row of an older fold version.
    let mut old = wait_row(&state, "agree-old-fold").await.expect("row");
    old.fold_version = crate::wait_state::WAIT_FOLD_VERSION - 1;
    let mut tx = ah_local_db::SessionWaitStateStore::begin_write(pool).await.expect("tx");
    ah_local_db::SessionWaitStateStore::upsert_in_tx(&mut tx, &old)
        .await
        .expect("age the row");
    tx.commit().await.expect("commit");

    let ids = [
        "agree-store-park",
        "agree-store-release",
        "agree-recording-only",
        "agree-status-mismatch",
        "agree-unknown",
        "agree-old-fold",
        "agree-login",
    ];
    let (views, inbox) = agreeing_views(&state, &ids).await;
    let kind = |id: &str| views[id].item.as_ref().map(|(kind, _)| kind.as_str());
    let shown = |id: &str| views[id].list.clone();
    let waiting_on_operator = Some("waiting_on_operator".to_string());

    assert_eq!(kind("agree-store-park"), Some("blocked_question"));
    assert_eq!(
        shown("agree-store-park"),
        (true, waiting_on_operator.clone())
    );
    assert!(!shown("agree-store-release").0, "the resume released it");
    assert_eq!(kind("agree-login"), Some("login_request"));
    assert_eq!(views["agree-login"].source.as_deref(), Some("login-req-1"));
    assert_eq!(
        views["agree-store-release"].source, None,
        "no wait, no source"
    );
    assert_eq!(kind("agree-recording-only"), Some("ended_turn"));
    assert_eq!(
        views["agree-recording-only"].item.as_ref().map(|(_, id)| id.clone()),
        Some(format!("agree-recording-only@{}", at(10))),
        "the wait starts at the recorded park"
    );
    assert!(
        !shown("agree-status-mismatch").0,
        "a completed session's turn end is no wait, whatever the recording says"
    );
    assert_eq!(
        shown("agree-unknown"),
        (false, Some(crate::wait_state::UNKNOWN_STATE.to_string())),
        "no row: unknown, and no item"
    );
    assert!(inbox.unknown >= 1, "the inbox counts it: {}", inbox.unknown);
    assert_eq!(
        shown("agree-old-fold"),
        (true, waiting_on_operator.clone()),
        "an older fold version is read as it is"
    );
    assert!(inbox.backfill.is_some(), "the backfill is not done");

    // The backfill refolds the old row and builds the missing one; the three
    // still agree, now on the rebuilt rows.
    let source = crate::wait_state::history_source(&state).expect("a history source");
    let mut skipped = std::collections::HashSet::new();
    while crate::wait_state::backfill_pass(pool, &source, &mut skipped)
        .await
        .expect("a backfill pass")
        .found_work()
    {}
    let (views, inbox) = agreeing_views(&state, &ids).await;
    let rebuilt = wait_row(&state, "agree-old-fold").await.expect("row");
    assert_eq!(rebuilt.fold_version, crate::wait_state::WAIT_FOLD_VERSION);
    assert_eq!(rebuilt.origin, ah_local_db::WaitStateOrigin::Backfill);
    assert_eq!(
        views["agree-old-fold"].list,
        (true, waiting_on_operator.clone())
    );
    assert_eq!(
        views["agree-unknown"].item.as_ref().map(|(kind, _)| kind.as_str()),
        Some("ended_turn"),
        "the backfill built its row from its history"
    );
    assert!(!views["agree-status-mismatch"].list.0);
    assert_eq!((inbox.backfill, inbox.unknown), (None, 0), "complete");
}

/// M16: a server restarted over 5k sessions that have rows reads them: its
/// inbox reads no session's history (every history read is counted,
/// `crate::handlers::sessions::history_loads`), and `GET /api/v1/inbox`
/// answers in under 100 ms. The only histories read after the answer are the
/// cache-warmth hydrations the inbox queued in the background for its items,
/// at most one per item.
///
/// @tag inbox-prioritization
/// @tag integration
/// @spec specs/Session-Activity-States.md#the-wait-state-is-kept-per-session
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_restart_reads_rows_with_zero_replay_for_5k_sessions() {
    const SESSIONS: usize = 5_000;
    const EVERY_WAITING: usize = 50;
    let dir = tempfile::tempdir().expect("temp dir");
    {
        let (state, aborts) = wait_state_server(dir.path(), false).await;
        let pool = state.db.pool();
        let mut tx = ah_local_db::SessionWaitStateStore::begin_write(pool).await.expect("tx");
        for index in 0..SESSIONS {
            let id = format!("restart-{index:05}");
            sqlx::query(
                "INSERT INTO sessions (id, org_id, status, started_at) \
                 VALUES (?, ?, 'running', '2026-11-18T00:00:00.000Z')",
            )
            .bind(&id)
            .bind(ah_local_db::DEFAULT_TENANT_ID)
            .execute(&mut *tx)
            .await
            .expect("insert a session");
            let mut row = crate::wait_state::WaitStateRow::empty(
                &id,
                Some(ah_local_db::DEFAULT_TENANT_ID.to_string()),
                None,
                Some(SessionStatus::Running),
                ah_local_db::WaitStateOrigin::Live,
            );
            if index % EVERY_WAITING == 0 {
                row = crate::wait_state::advance(
                    Some(row),
                    &id,
                    crate::wait_state::Stream::Store,
                    1,
                    &question(1, "Which branch?"),
                    None,
                )
                .expect("the question parks");
            }
            ah_local_db::SessionWaitStateStore::upsert_in_tx(
                &mut tx,
                &row.to_record().expect("record"),
            )
            .await
            .expect("write the row");
        }
        tx.commit().await.expect("commit");
        stop_background(aborts);
    }

    let loads_before = crate::handlers::sessions::history_loads();
    let (state, aborts) = wait_state_server(dir.path(), false).await;
    let started = std::time::Instant::now();
    let inbox = inbox_for(
        &state,
        &FilterQuery::default(),
        ah_local_db::DEFAULT_TENANT_ID,
        None,
        true,
    )
    .await
    .expect("the inbox");
    let elapsed = started.elapsed();
    // No history was read to answer: the only histories this process can
    // have read since the restart are the cache-warmth hydrations the inbox
    // queued, which run in the background.
    let read_loads = crate::handlers::sessions::history_loads() - loads_before;
    let queued = state.cache_warmth.queued_hydrations();
    assert!(
        read_loads <= queued,
        "{read_loads} histories read by the answer, {queued} of them queued cache-warmth \
         hydrations: the rest are replays"
    );
    let waiting = SESSIONS / EVERY_WAITING;
    assert_eq!(
        inbox.items.len(),
        waiting,
        "every waiting session, from its row"
    );
    assert_eq!(
        (inbox.backfill, inbox.unknown),
        (None, 0),
        "every row is complete"
    );
    assert!(
        elapsed < Duration::from_millis(100),
        "the inbox over {SESSIONS} sessions answered in {elapsed:?}"
    );

    // Zero replay: every history read since the restart is a cache-warmth
    // hydration the inbox queued, and it queued at most one per item.
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let loads = crate::handlers::sessions::history_loads() - loads_before;
        let queued = state.cache_warmth.queued_hydrations();
        if loads == queued {
            assert!(
                queued <= u64::try_from(waiting).expect("count"),
                "{queued} hydrations queued for {waiting} items"
            );
            break;
        }
        assert!(
            loads < queued && std::time::Instant::now() < deadline,
            "{loads} histories read since the restart, {queued} of them queued cache-warmth \
             hydrations: the rest are replays"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    stop_background(aborts);
}

/// Append `event` to `id`'s `session_events` through `store`, in its durable
/// form, as the session store appends it.
async fn store_event(store: &ah_local_db::SessionEventStore<'_>, id: &str, event: SessionEvent) {
    let (kind, payload) =
        ah_rest_api_contract::durable_session_event(&event).expect("durable form");
    store.append(id, &kind, Some(&payload)).await.expect("append");
}

/// M16: the backfill's `done` count rises from 0 to the total, eight sessions
/// a pass, newest first; a `partial` row (started by a live event of a
/// session that had no row) is rebuilt from the whole history; and a live
/// event stored while the backfill replays a session is kept: the backfill
/// does not write its replay over the row the event wrote, and rebuilds the
/// session again later with the event in its history.
///
/// @tag inbox-prioritization
/// @tag integration
/// @spec specs/Session-Activity-States.md#the-wait-state-is-kept-per-session
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_wait_state_backfill_progress_and_no_lost_live_event() {
    const HISTORIES: usize = 20;
    let dir = tempfile::tempdir().expect("temp dir");
    let (state, aborts) = wait_state_server(dir.path(), false).await;
    // The test drives the backfill itself.
    stop_background(aborts);
    let pool = state.db.pool();
    let source = crate::wait_state::history_source(&state).expect("a history source");
    assert_eq!(source, crate::wait_state::HistorySource::Store);
    let unhooked = ah_local_db::SessionEventStore::new(pool);
    let hooked = ah_local_db::SessionEventStore::new(pool)
        .with_hook(Some(crate::wait_state::WaitStateHook::shared()));
    let session = |id: String, minute: usize| async move {
        sqlx::query(
            "INSERT INTO sessions (id, org_id, status, started_at) VALUES (?, ?, 'running', ?)",
        )
        .bind(&id)
        .bind(ah_local_db::DEFAULT_TENANT_ID)
        .bind(format!("2026-11-18T00:{minute:02}:00.000Z"))
        .execute(pool)
        .await
        .expect("insert a session");
    };

    // Sessions from before the rows existed: a history and no row. The two
    // oldest are the racer and the partial one.
    session("backfill-racer".to_string(), 0).await;
    store_event(&unhooked, "backfill-racer", question(1, "Racing?")).await;
    session("backfill-partial".to_string(), 1).await;
    store_event(&unhooked, "backfill-partial", parked(1)).await;
    let mut ids = Vec::new();
    for index in 0..HISTORIES {
        let id = format!("backfill-{index:02}");
        session(id.clone(), 10 + index).await;
        store_event(&unhooked, &id, parked(1)).await;
        if index % 2 == 1 {
            store_event(
                &unhooked,
                &id,
                SessionEvent::session_resumed(SessionDeliverer::Human, at(2)),
            )
            .await;
        }
        ids.push(id);
    }
    let total = u64::try_from(HISTORIES + 2).expect("count");
    let read = || async {
        inbox_for(
            &state,
            &FilterQuery::default(),
            ah_local_db::DEFAULT_TENANT_ID,
            None,
            true,
        )
        .await
        .expect("the inbox")
    };
    let inbox = read().await;
    assert_eq!(
        inbox.backfill,
        Some(ah_rest_api_contract::InboxBackfill { done: 0, total })
    );
    assert_eq!(inbox.unknown, total);
    assert!(inbox.items.is_empty(), "no row, no item");

    // A live event of the partial session: its row starts from the question
    // alone (`partial`), the park before it unseen.
    store_event(&hooked, "backfill-partial", question(5, "Now?")).await;
    let partial = wait_row(&state, "backfill-partial").await.expect("a partial row");
    assert_eq!(partial.origin, ah_local_db::WaitStateOrigin::Partial);
    assert_eq!(
        read().await.unknown,
        total,
        "a partial row is not known yet"
    );

    // The backfill replays the racer; a live resume is stored meanwhile and
    // starts its row. The replay, which saw only the question, is not written
    // over it.
    let replayed = crate::wait_state::rebuild_row(pool, &source, "backfill-racer", "test")
        .await
        .expect("rebuild")
        .expect("a readable history");
    assert!(
        replayed.record.needs_input,
        "the replay saw the question only"
    );
    store_event(
        &hooked,
        "backfill-racer",
        SessionEvent::session_resumed(SessionDeliverer::Human, at(2)),
    )
    .await;
    assert!(
        !crate::wait_state::commit_rebuilt(pool, &replayed).await.expect("commit"),
        "the replay is refused: the row changed while it was read"
    );
    let raced = wait_row(&state, "backfill-racer").await.expect("the live row");
    assert!(!raced.needs_input, "the live resume is kept");

    // Passes of eight, newest first, until done.
    let mut skipped = std::collections::HashSet::new();
    let first = crate::wait_state::backfill_pass(pool, &source, &mut skipped)
        .await
        .expect("a pass");
    assert_eq!(first.built, crate::wait_state::BACKFILL_BATCH);
    for (index, id) in ids.iter().enumerate() {
        let newest = index >= HISTORIES - crate::wait_state::BACKFILL_BATCH;
        assert_eq!(
            wait_row(&state, id).await.is_some(),
            newest,
            "{id}: the first pass builds the newest sessions"
        );
    }
    let mut done = vec![read().await.backfill.map_or(total, |backfill| backfill.done)];
    while crate::wait_state::backfill_pass(pool, &source, &mut skipped)
        .await
        .expect("a pass")
        .found_work()
    {
        done.push(read().await.backfill.map_or(total, |backfill| backfill.done));
    }
    assert!(
        done.windows(2).all(|pair| pair[0] <= pair[1]),
        "done only rises: {done:?}"
    );
    assert_eq!(
        done.last(),
        Some(&total),
        "done reaches the total: {done:?}"
    );
    let inbox = read().await;
    assert_eq!((inbox.backfill, inbox.unknown), (None, 0));

    // The partial row, rebuilt from the whole history: the wait started at
    // the park, before the question refined it.
    let rebuilt = wait_row(&state, "backfill-partial").await.expect("row");
    assert_eq!(rebuilt.origin, ah_local_db::WaitStateOrigin::Backfill);
    assert_eq!(rebuilt.kind.as_deref(), Some("blocked_question"));
    let waiting = crate::wait_state::waiting_of(&rebuilt).expect("it waits");
    assert_eq!(waiting.since, time(1), "the park the live row never saw");
    // The racer, rebuilt with the live resume in its history: released.
    let racer = wait_row(&state, "backfill-racer").await.expect("row");
    assert_eq!(racer.origin, ah_local_db::WaitStateOrigin::Backfill);
    assert!(!racer.needs_input, "the live event survived the backfill");
    // The items: the parks no resume followed, and the partial session.
    let mut listed = inbox
        .items
        .iter()
        .map(|item| item.session.as_ref().expect("a session item").id.clone())
        .collect::<Vec<_>>();
    listed.sort();
    let mut expected = ids
        .iter()
        .enumerate()
        .filter(|(index, _)| index % 2 == 0)
        .map(|(_, id)| id.clone())
        .chain(std::iter::once("backfill-partial".to_string()))
        .collect::<Vec<_>>();
    expected.sort();
    assert_eq!(listed, expected);
}

/// PIN 25.3 (rolled back 2026-11-30): the wait-state backfill is paced like
/// the recordings' backfill, and takes the active sessions first. On the
/// first start of a hub whose sessions have no rows yet (~29.5k on
/// production), an unpaced backfill replayed every history back to back.
///
/// A running session older than eight ended ones is in the first pass: the
/// rows the inbox and the cards need are built first. And the pass rests
/// after every session it reads.
///
/// Revert checks: order the first pick by `started_at` alone (the
/// `missing_or_stale` query only) and the running session waits behind the
/// eight newer ended ones; drop the rest and `rested` is 0.
///
/// @tag inbox-prioritization
/// @tag integration
/// @spec specs/Session-Activity-States.md#the-wait-state-is-kept-per-session
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_wait_state_backfill_is_paced_and_takes_active_sessions_first() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (state, aborts) = wait_state_server(dir.path(), false).await;
    // The test drives the backfill itself.
    stop_background(aborts);
    let pool = state.db.pool();
    let source = crate::wait_state::history_source(&state).expect("a history source");
    let unhooked = ah_local_db::SessionEventStore::new(pool);
    let session = |id: &'static str, status: &'static str, minute: usize| async move {
        sqlx::query("INSERT INTO sessions (id, org_id, status, started_at) VALUES (?, ?, ?, ?)")
            .bind(id)
            .bind(ah_local_db::DEFAULT_TENANT_ID)
            .bind(status)
            .bind(format!("2026-11-18T00:{minute:02}:00.000Z"))
            .execute(pool)
            .await
            .expect("insert a session");
    };
    // The oldest session is the running one; ten newer ones ended.
    session("paced-running", "running", 0).await;
    store_event(&unhooked, "paced-running", parked(1)).await;
    const ENDED: [&str; 10] = [
        "paced-ended-0",
        "paced-ended-1",
        "paced-ended-2",
        "paced-ended-3",
        "paced-ended-4",
        "paced-ended-5",
        "paced-ended-6",
        "paced-ended-7",
        "paced-ended-8",
        "paced-ended-9",
    ];
    for (index, id) in ENDED.into_iter().enumerate() {
        session(id, "completed", 10 + index).await;
        store_event(&unhooked, id, parked(1)).await;
    }

    let mut skipped = std::collections::HashSet::new();
    let first = crate::wait_state::backfill_pass(pool, &source, &mut skipped)
        .await
        .expect("a pass");
    assert_eq!(first.built, crate::wait_state::BACKFILL_BATCH, "{first:?}");
    assert!(
        wait_row(&state, "paced-running").await.is_some(),
        "the active session is in the first pass, though it is the oldest"
    );
    assert_eq!(
        first.rested,
        first.built + first.overtaken + first.unreadable,
        "a rest after every session read: {first:?}"
    );
}

// ---------------------------------------------------------------------------
// What the evaluation scheduler reads (FM25 S2)

/// A local waiting item of session `session`, as the scheduler reads it.
fn local_item(session: &str, entered: u64) -> WaitingItem {
    WaitingItem {
        id: format!("{session}@{}", at(entered)),
        session_id: session.to_string(),
        kind: Kind::EndedTurn,
        entered_at: time(entered),
        question: None,
        request_id: None,
        status: SessionStatus::Running,
        warmth: None,
        manager_role: None,
        server: None,
        manager: None,
    }
}

/// A served item of session `session` on a connected server.
fn fleet_item(session: &str, entered: u64) -> InboxItem {
    let mut item = wire(session, SessionPriority::Normal, None, entered);
    item.id = format!("{session}@{}", at(entered));
    item.session.as_mut().expect("a session item").status = SessionStatus::Running;
    item
}

/// Every item the scheduler reads names its owning server: none for its own
/// server's, the catalog name for a connected server's. A connected server's
/// item carries what the scheduler evaluates it with: its kind, question,
/// request, the session's `manager` block when the server serves it (it may
/// not: the scheduler then reads it from the server when it evaluates), its
/// Manager role, and the session's status.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#a-fleets-inbox-through-the-local-daemon
#[test]
fn scheduler_items_carry_their_server() {
    let mut question = fleet_item("hub-session", 5);
    question.kind = InboxItemKind::BlockedQuestion;
    question.question = Some("Which branch?".into());
    question.request_id = Some("toolu_01".into());
    question.manager = Some(ah_rest_api_contract::ManagerRequest {
        auto_answer: vec![ah_domain_types::AutoAnswerCategory::Questions],
        auto_answer_timing: Some(ah_domain_types::AutoAnswerTiming::Earliest),
        ..Default::default()
    });
    question.manager_role = Some("manager".into());
    question.session.as_mut().expect("a session item").status = SessionStatus::Running;
    let read = scheduler_inbox(
        vec![local_item("own", 1)],
        time(10),
        vec![("hub".into(), Ok(served(vec![question.clone()], None)))],
        &std::collections::HashSet::new(),
    );
    assert_eq!(read.read_at, time(10));
    assert!(read.degraded.is_empty());
    let servers: Vec<_> = read
        .items
        .iter()
        .map(|item| (item.session_id.as_str(), item.server.as_deref()))
        .collect();
    assert_eq!(servers, [("own", None), ("hub-session", Some("hub"))]);
    let remote = &read.items[1];
    assert_eq!(remote.id, question.id);
    assert_eq!(remote.kind, Kind::BlockedQuestion);
    assert_eq!(remote.entered_at, time(5));
    assert_eq!(remote.question.as_deref(), Some("Which branch?"));
    assert_eq!(remote.request_id.as_deref(), Some("toolu_01"));
    assert_eq!(remote.manager, question.manager);
    assert_eq!(remote.manager_role.as_deref(), Some("manager"));
    assert_eq!(remote.status, SessionStatus::Running);
}

/// A session this server holds itself is its own item, not the hub's copy:
/// the hub lists a direct session this server registered under the same item
/// id, and only the local item is read. Two connected servers listing the
/// same item give it once, the first by name.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#a-fleets-inbox-through-the-local-daemon
#[test]
fn scheduler_items_leave_out_fleet_items_of_local_sessions() {
    let local: std::collections::HashSet<String> =
        ["own".to_string(), "own-not-waiting".to_string()].into_iter().collect();
    let read = scheduler_inbox(
        vec![local_item("own", 1)],
        time(10),
        vec![
            (
                "hub".into(),
                Ok(served(
                    vec![
                        fleet_item("own", 1),
                        // Not waiting on this server yet: still its own.
                        fleet_item("own-not-waiting", 2),
                        fleet_item("shared", 3),
                        fleet_item("hub-only", 4),
                    ],
                    None,
                )),
            ),
            (
                "another".into(),
                Ok(served(vec![fleet_item("shared", 3)], None)),
            ),
        ],
        &local,
    );
    let items: Vec<_> = read
        .items
        .iter()
        .map(|item| (item.session_id.as_str(), item.server.as_deref()))
        .collect();
    assert_eq!(
        items,
        [
            ("own", None),
            ("shared", Some("another")),
            ("hub-only", Some("hub"))
        ]
    );
}

/// The items of a server that could not be read have not left the inbox:
/// the read names it degraded, and its items keep their claims and
/// evaluation records. An item that a read server, or this server, no
/// longer lists has left.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#a-fleets-inbox-through-the-local-daemon
#[test]
fn a_degraded_server_keeps_its_items_claims() {
    let read = scheduler_inbox(
        vec![local_item("own", 1)],
        time(10),
        vec![
            (
                "hub".into(),
                Err("its inbox did not answer within 5 s".into()),
            ),
            (
                "another".into(),
                Ok(served(vec![fleet_item("listed", 3)], None)),
            ),
        ],
        &std::collections::HashSet::new(),
    );
    assert_eq!(read.degraded, ["hub"]);
    let hub_item = format!("hub-session@{}", at(2));
    assert!(
        !read.has_left(&hub_item, Some("hub")),
        "an item of a degraded server has not left"
    );
    assert!(read.has_left(&format!("gone@{}", at(4)), Some("another")));
    assert!(!read.has_left(&format!("listed@{}", at(3)), Some("another")));
    assert!(read.has_left(&format!("answered@{}", at(1)), None));
    assert!(!read.has_left(&format!("own@{}", at(1)), None));
}

/// M16, third review gap 3: a restart after which statuses were written
/// into `sessions` outside the store for a tenth of 5k sessions (the
/// daemon's start-up sweep's `interrupted`, a recorder's `completed`), so
/// their rows drift. The first inbox read answers in under 100 ms, reading
/// each drifted row as its catch-up will write it: a question outlives its
/// interrupted agent, while a completed session's ended turn is no wait,
/// though its stored row still says it is. The rows are caught up in the
/// background.
///
/// @tag inbox-prioritization
/// @tag integration
/// @spec specs/Session-Activity-States.md#the-wait-state-is-kept-per-session
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_restart_with_status_drift_answers_in_100ms_for_5k_sessions() {
    const SESSIONS: usize = 5_000;
    const EVERY_WAITING: usize = 50;
    const EVERY_DRIFTED: usize = 10;
    // Of the waiting sessions, these ended a turn and then completed.
    const EVERY_COMPLETED: usize = 100;
    let dir = tempfile::tempdir().expect("temp dir");
    {
        let (state, aborts) = wait_state_server(dir.path(), false).await;
        let pool = state.db.pool();
        let mut tx = ah_local_db::SessionWaitStateStore::begin_write(pool).await.expect("tx");
        for index in 0..SESSIONS {
            let id = format!("restart-{index:05}");
            let status = if index % EVERY_COMPLETED == 0 {
                "completed"
            } else if index % EVERY_DRIFTED == 0 {
                "interrupted"
            } else {
                "running"
            };
            sqlx::query(
                "INSERT INTO sessions (id, org_id, status, started_at) \
                 VALUES (?, ?, ?, '2026-11-18T00:00:00.000Z')",
            )
            .bind(&id)
            .bind(ah_local_db::DEFAULT_TENANT_ID)
            .bind(status)
            .execute(&mut *tx)
            .await
            .expect("insert a session");
            let mut row = crate::wait_state::WaitStateRow::empty(
                &id,
                Some(ah_local_db::DEFAULT_TENANT_ID.to_string()),
                None,
                Some(SessionStatus::Running),
                ah_local_db::WaitStateOrigin::Live,
            );
            if index % EVERY_WAITING == 0 {
                let park = if index % EVERY_COMPLETED == 0 {
                    parked(1)
                } else {
                    question(1, "Which branch?")
                };
                row = crate::wait_state::advance(
                    Some(row),
                    &id,
                    crate::wait_state::Stream::Store,
                    1,
                    &park,
                    None,
                )
                .expect("the park parks");
            }
            ah_local_db::SessionWaitStateStore::upsert_in_tx(
                &mut tx,
                &row.to_record().expect("record"),
            )
            .await
            .expect("write the row");
        }
        tx.commit().await.expect("commit");
        stop_background(aborts);
    }
    let (state, aborts) = wait_state_server(dir.path(), false).await;
    let started = std::time::Instant::now();
    let inbox = inbox_for(
        &state,
        &FilterQuery::default(),
        ah_local_db::DEFAULT_TENANT_ID,
        None,
        true,
    )
    .await
    .expect("the inbox");
    let first = started.elapsed();
    let started = std::time::Instant::now();
    let _ = inbox_for(
        &state,
        &FilterQuery::default(),
        ah_local_db::DEFAULT_TENANT_ID,
        None,
        true,
    )
    .await
    .expect("the inbox");
    let second = started.elapsed();
    assert!(
        first < Duration::from_millis(100),
        "first read after a drifting restart took {first:?} ({} items; the second took {second:?})",
        inbox.items.len()
    );
    // The interrupted questions are still items; the completed sessions'
    // ended turns are not, though their stored rows wait.
    assert_eq!(
        inbox.items.len(),
        SESSIONS / EVERY_WAITING - SESSIONS / EVERY_COMPLETED
    );
    for item in &inbox.items {
        assert_eq!(
            item.session.as_ref().expect("a session item").status,
            SessionStatus::Interrupted,
            "{}",
            item.session.as_ref().expect("a session item").id
        );
    }
    // The idle drifted rows are caught up in the background.
    let pool = state.db.pool();
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let drift = ah_local_db::SessionWaitStateStore::status_drift(pool, None)
            .await
            .expect("the drift");
        if drift.is_empty() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{} rows still drift after the background catch-up",
            drift.len()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    stop_background(aborts);
}

/// M16, third review gap 1: a login-required wait recorded by the store.
/// The list and the detail show the same `awaiting_input_source`, the
/// login's request, though the row's `request_id` (what an answer resolves)
/// stays empty.
///
/// @tag inbox-prioritization
/// @tag integration
/// @spec specs/Session-Activity-States.md#the-wait-state-is-kept-per-session
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_list_and_detail_agree_on_a_login_waits_source() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (state, aborts) = wait_state_server(dir.path(), true).await;
    stop_background(aborts);
    register_session(&state, "probe-login", SessionStatus::Running).await;
    state
        .session_store
        .add_session_event(
            "probe-login",
            SessionEvent::login_required("login-req-1", "anthropic", "cli", at(1)),
        )
        .await
        .expect("login");
    crate::recording_summaries::catch_up(&state).await.expect("fold");
    let tenant = ah_local_db::TenantContext::default();
    let listed = crate::handlers::sessions::list_sessions(
        axum::Extension(tenant.clone()),
        axum::Extension(ah_local_db::TeamContext::new(tenant.clone(), None)),
        axum::extract::State(state.clone()),
        axum::extract::Query(FilterQuery::default()),
        axum::http::Extensions::new(),
    )
    .await
    .expect("the list")
    .0;
    let in_list = listed.items.iter().find(|s| s.id == "probe-login").expect("listed").clone();
    let detail = crate::handlers::sessions::get_session(
        axum::Extension(tenant.clone()),
        axum::extract::State(state.clone()),
        axum::extract::Path("probe-login".to_string()),
    )
    .await
    .unwrap_or_else(|_| panic!("detail"))
    .0
    .session;
    assert_eq!(
        (
            in_list.activity.awaiting_input,
            in_list.activity.awaiting_input_source.clone()
        ),
        (
            detail.activity.awaiting_input,
            detail.activity.awaiting_input_source.clone()
        ),
        "list and detail agree on the wait and its source"
    );
    assert_eq!(
        in_list.activity.awaiting_input_source.as_deref(),
        Some("login-req-1")
    );
}

/// Every wait that names a request carries it as the item's `requestId`
/// (`specs/Inbox-Prioritization.md` § "A fleet's inbox through the local
/// daemon", "What an item carries"): a login request and an approval
/// request as well as a question, so a card or a scheduler can answer the
/// request it shows.
#[test]
fn a_login_or_approval_wait_carries_its_request() {
    let login = WaitFold::of(&[SessionEvent::login_required(
        "login-7",
        "anthropic",
        "claude",
        at(10),
    )]);
    let waiting = login.waiting().expect("a login wait");
    assert_eq!(waiting.kind, ah_inbox::InboxItemKind::LoginRequest);
    assert_eq!(waiting.request_id.as_deref(), Some("login-7"));

    let approval = WaitFold::of(&[SessionEvent::approval_required(
        "approval-3",
        "publication.approve",
        "Send an introduction",
        at(10),
    )]);
    let waiting = approval.waiting().expect("an approval wait");
    assert_eq!(waiting.kind, ah_inbox::InboxItemKind::ApprovalRequest);
    assert_eq!(waiting.request_id.as_deref(), Some("approval-3"));

    // A question that arrives while the login is pending does not take its
    // place on the login item.
    let both = WaitFold::of(&[
        SessionEvent::login_required("login-8", "anthropic", "claude", at(10)),
        question(11, "Rebase?"),
    ]);
    let waiting = both.waiting().expect("a login wait");
    assert_eq!(waiting.kind, ah_inbox::InboxItemKind::LoginRequest);
    assert_eq!(waiting.request_id.as_deref(), Some("login-8"));

    // A question's request is kept, as before.
    let asked = WaitFold::of(&[question(10, "Rebase?")]);
    let waiting = asked.waiting().expect("a question");
    assert!(waiting.request_id.is_some(), "{waiting:?}");
}

/// An ended turn carries the agent's last message of the turn, which the
/// inbox page's ended-turn card shows (`specs/WebUI-PRD.md` WINBOX-REQ2,
/// `specs/REST-Service/API.md` § Inbox, `lastMessage`).
#[test]
fn an_ended_turn_carries_the_agent_s_last_message_of_the_turn() {
    let said = |text: &str, offset| SessionEvent::thought(text.to_string(), None, at(offset));
    let thinking = |text: &str, offset| {
        SessionEvent::thought(
            text.to_string(),
            Some("session-file:thinking".to_string()),
            at(offset),
        )
    };

    // The last message the agent said, not its thinking after it.
    let fold = WaitFold::of(&[
        said("Looking at the tests.", 1),
        said("Done: the branch is pushed.", 2),
        thinking("Should I also update the docs?", 3),
        parked(4),
    ]);
    let waiting = fold.waiting().expect("an ended turn");
    assert_eq!(waiting.kind, ah_inbox::InboxItemKind::EndedTurn);
    assert_eq!(
        waiting.last_message.as_deref(),
        Some("Done: the branch is pushed.")
    );

    // A message of an earlier turn is not this turn's: the user's input
    // started a new one.
    let fold = WaitFold::of(&[
        said("First turn's answer.", 1),
        parked(2),
        SessionEvent::user_input("Go on.".to_string(), "text", None, None, at(3)),
        parked(4),
    ]);
    let waiting = fold.waiting().expect("an ended turn");
    assert_eq!(waiting.last_message, None, "{waiting:?}");

    // The final message recorded after the stop hook's park still reaches
    // the ended turn; a message of only whitespace does not replace it.
    let fold = WaitFold::of(&[
        said("Working on it.", 1),
        parked(2),
        said("Done: all tests pass.", 3),
        said("   ", 4),
    ]);
    let waiting = fold.waiting().expect("an ended turn");
    assert_eq!(
        waiting.last_message.as_deref(),
        Some("Done: all tests pass.")
    );

    // A long message is bounded, on a character boundary.
    let long = "é".repeat(LAST_MESSAGE_MAX_CHARS + 50);
    let fold = WaitFold::of(&[said(&long, 1), parked(2)]);
    let kept = fold.waiting().expect("an ended turn").last_message.clone().expect("kept");
    assert!(
        kept.chars().count() <= LAST_MESSAGE_MAX_CHARS + 1,
        "{}",
        kept.chars().count()
    );
    assert!(kept.ends_with('…'), "marked as cut");
}

fn gate_park(offset: u64, request: &str, category: &str, summary: &str) -> SessionEvent {
    SessionEvent::approval_required(request, category, summary, at(offset))
}

fn gate_decided(offset: u64, request: &str) -> SessionEvent {
    SessionEvent::session_activity_observation(
        GATE_DECIDED,
        format!(r#"{{"request":"{request}"}}"#),
        at(offset),
    )
}

fn gate_ids(fold: &WaitFold) -> Vec<(ah_rest_api_contract::InboxSecurityGate, u64)> {
    fold.gates().map(|gate| (gate.gate, gate.request_id)).collect()
}

/// A broker's park (an `approval_required` of category `sudo` or `egress`)
/// is a gate beside the session's own wait, until its `ah.gate.decided`; a
/// repeated park keeps the first, and a decision of an unknown request
/// changes nothing (`specs/Sandboxing/Sudo-Broker.md` § Approval transport).
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Sandboxing/Sudo-Broker.md#approval-transport
#[test]
fn test_a_broker_park_is_a_gate_until_decided() {
    use ah_rest_api_contract::InboxSecurityGate::{Egress, Sudo};
    let mut fold = WaitFold::of(&[question(10, "Rebase?"), parked(11)]);
    let own_wait = fold.waiting().cloned();

    fold.apply(&gate_park(
        12,
        "sudo:7",
        "sudo",
        "systemctl  restart\n docker",
    ));
    fold.apply(&gate_park(13, "egress:2", "egress", "example.com:443"));
    // Keyed by request id: `egress:2` sorts before `sudo:7`.
    assert_eq!(gate_ids(&fold), vec![(Egress, 2), (Sudo, 7)]);
    let sudo = fold.gates().find(|gate| gate.gate == Sudo).expect("sudo gate").clone();
    assert_eq!(sudo.summary, "systemctl restart docker");
    assert_eq!(sudo.since, time(12));
    assert_eq!(
        fold.waiting().cloned(),
        own_wait,
        "a gate is not the session's own wait"
    );

    fold.apply(&gate_park(20, "sudo:7", "sudo", "other"));
    let again = fold.gates().find(|gate| gate.gate == Sudo).expect("sudo gate");
    assert_eq!(
        (again.summary.as_str(), again.since),
        ("systemctl restart docker", time(12))
    );

    fold.apply(&gate_decided(21, "sudo:99"));
    assert_eq!(fold.gates().count(), 2);

    fold.apply(&gate_decided(22, "sudo:7"));
    assert_eq!(gate_ids(&fold), vec![(Egress, 2)]);
    assert_eq!(fold.waiting().cloned(), own_wait);
}

/// A broker lives as long as its launcher: a final status (a stop or an
/// interruption included) or a later execution's start voids every gate it
/// parked; a `session_resumed` within the execution (an answered question)
/// and a running or paused status do not.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Sandboxing/Sudo-Broker.md#approval-transport
#[test]
fn test_the_end_of_the_launcher_s_execution_voids_the_gates() {
    for end in [
        status(20, SessionStatus::Stopped),
        status(20, SessionStatus::Interrupted),
        status(20, SessionStatus::Completed),
        status(20, SessionStatus::Queued),
        status(20, SessionStatus::Provisioning),
    ] {
        let events = vec![gate_park(10, "sudo:1", "sudo", "id"), end.clone()];
        assert_eq!(WaitFold::of(&events).gates().count(), 0, "{end:?}");
    }
    for within in [
        SessionEvent::session_resumed(SessionDeliverer::Human, at(20)),
        status(20, SessionStatus::Running),
        status(20, SessionStatus::Paused),
        // A paused session resumes into the same execution.
        status(20, SessionStatus::Resuming),
    ] {
        let events = vec![
            question(9, "Rebase?"),
            gate_park(10, "egress:1", "egress", "a.example:443"),
            within.clone(),
        ];
        assert_eq!(WaitFold::of(&events).gates().count(), 1, "{within:?}");
    }
}

/// A gate's park and decision change the tracker's inbox, so they wake its
/// stream, hydrated or not.
///
/// @tag inbox-prioritization
/// @tag unit
#[test]
fn test_a_gate_park_or_decision_wakes_the_inbox() {
    assert!(WaitFold::touches_gates(&gate_park(
        1, "sudo:1", "sudo", "id"
    )));
    assert!(WaitFold::touches_gates(&gate_decided(2, "sudo:1")));
    assert!(!WaitFold::touches_gates(&gate_park(1, "r", "budget", "x")));
    assert!(!WaitFold::touches_gates(&parked(1)));
}

fn handed(offset: u64, id: &str) -> SessionEvent {
    SessionEvent::command_handed_to_person(
        "s1",
        ah_rest_api_contract::HandedOverCommandFields {
            id,
            command_line: "npm login",
            classification: "interactive",
            reason: "it asks for a one-time password",
            last_output: &["Username:".to_string()],
        },
        at(offset),
    )
}

fn returned(
    offset: u64,
    id: &str,
    outcome: ah_rest_api_contract::CommandReturnOutcome,
) -> SessionEvent {
    SessionEvent::command_returned(id, outcome, None, &[], at(offset))
}

/// A command the agent handed to a person is an item beside the session's
/// own wait from its `command_handed_to_person` until its `command_returned`,
/// whatever the outcome; a repeated hand-over keeps the first
/// (`specs/REST-Service/API.md` § Inbox, `interactive_command`).
///
/// @tag inbox-prioritization
/// @tag unit
#[test]
fn test_a_handed_over_command_is_held_until_it_returns() {
    use ah_rest_api_contract::CommandReturnOutcome::{Exited, HandedBack, Killed};
    let mut fold = WaitFold::of(&[question(10, "Rebase?"), parked(11)]);
    let own_wait = fold.waiting().cloned();
    fold.apply(&handed(12, "cmd-1"));
    fold.apply(&handed(13, "cmd-2"));
    fold.apply(&handed(14, "cmd-3"));
    fold.apply(&handed(20, "cmd-1"));
    let held: Vec<_> = fold.commands().cloned().collect();
    assert_eq!(held.len(), 3);
    assert_eq!(held[0].id, "cmd-1");
    assert_eq!(held[0].since, time(12), "the first hand-over is kept");
    assert_eq!(held[0].command_line, "npm login");
    assert_eq!(held[0].last_output, vec!["Username:".to_string()]);
    assert_eq!(held[0].pty, "/api/v1/sessions/s1/commands/cmd-1/pty");
    assert_eq!(
        fold.waiting().cloned(),
        own_wait,
        "beside the session's own wait"
    );

    fold.apply(&returned(21, "cmd-1", Exited));
    fold.apply(&returned(22, "cmd-2", HandedBack));
    fold.apply(&returned(23, "cmd-unknown", Killed));
    let ids: Vec<_> = fold.commands().map(|held| held.id.clone()).collect();
    assert_eq!(ids, vec!["cmd-3".to_string()]);
    fold.apply(&returned(24, "cmd-3", Killed));
    assert_eq!(fold.commands().count(), 0);
    assert_eq!(fold.waiting().cloned(), own_wait);
}

/// The execution's terminal holds the command: a final status, or a later
/// execution's start, takes it out; a `session_resumed` within the execution
/// does not.
///
/// @tag inbox-prioritization
/// @tag unit
#[test]
fn test_the_end_of_the_execution_takes_its_commands_out() {
    for end in [
        status(20, SessionStatus::Stopped),
        status(20, SessionStatus::Interrupted),
        status(20, SessionStatus::Completed),
        status(20, SessionStatus::Queued),
        status(20, SessionStatus::Provisioning),
    ] {
        let events = vec![handed(10, "cmd-1"), end.clone()];
        assert_eq!(WaitFold::of(&events).commands().count(), 0, "{end:?}");
    }
    // A pause and its resume keep the execution, and its command.
    for within in [
        SessionEvent::session_resumed(SessionDeliverer::Human, at(20)),
        status(20, SessionStatus::Paused),
        status(21, SessionStatus::Resuming),
        status(22, SessionStatus::Running),
    ] {
        let events = vec![handed(10, "cmd-1"), within.clone()];
        assert_eq!(WaitFold::of(&events).commands().count(), 1, "{within:?}");
    }
}

/// A hydrated tracker follows a hand-over, a return, and a later execution's
/// start live, as its history fold does, and each wakes the inbox.
///
/// @tag inbox-prioritization
/// @tag unit
#[tokio::test]
async fn test_the_tracker_follows_commands_and_a_new_execution_live() {
    let tracker = InboxTracker::default();
    tracker.watching.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = tracker
        .waiting("s1", || async { vec![status(1, SessionStatus::Running)] })
        .await;
    let changed = tracker.change_signal();
    let notified = changed.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    tracker.observe("s1", &handed(10, "cmd-1"));
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(5), notified).await.is_ok(),
        "a hand-over wakes the inbox"
    );
    assert_eq!(
        tracker.commands("s1", || async { Vec::new() }).await.len(),
        1
    );

    tracker.observe("s1", &gate_park(11, "sudo:1", "sudo", "id"));
    tracker.observe("s1", &status(12, SessionStatus::Queued));
    assert!(
        tracker.commands("s1", || async { Vec::new() }).await.is_empty(),
        "a later execution's start takes the command out live"
    );
    assert!(
        tracker.gates("s1", || async { Vec::new() }).await.is_empty(),
        "and the gate"
    );
}

/// A handed-over command's text is the agent's and the process's: the inbox
/// keeps it bounded, the last output lines nearest the prompt, and shows the
/// spec's fallback for a hand-over that gave no reason.
///
/// @tag inbox-prioritization
/// @tag unit
#[test]
fn test_a_handed_over_commands_text_is_bounded() {
    let long = "x".repeat(COMMAND_TEXT_MAX_CHARS + 50);
    let lines: Vec<String> =
        (0..COMMAND_OUTPUT_MAX_LINES + 5).map(|i| format!("line {i}")).collect();
    let event = SessionEvent::command_handed_to_person(
        "s1",
        ah_rest_api_contract::HandedOverCommandFields {
            id: "cmd-1",
            command_line: &long,
            classification: "interactive",
            reason: "  ",
            last_output: &lines,
        },
        at(10),
    );
    let fold = WaitFold::of(&[event]);
    let held = fold.commands().next().expect("held");
    assert_eq!(
        held.command_line.chars().count(),
        COMMAND_TEXT_MAX_CHARS + 1
    );
    assert!(held.command_line.ends_with('…'));
    assert_eq!(held.reason, "The agent asked for a person");
    assert_eq!(held.last_output.len(), COMMAND_OUTPUT_MAX_LINES);
    assert_eq!(
        held.last_output.last().map(String::as_str),
        Some(lines.last().unwrap().as_str())
    );
}

// ---------------------------------------------------------------------------
// Unreviewed notes (`specs/Inbox-Prioritization.md` § Inbox Items,
// `unreviewed_note`; `specs/REST-Service/API.md` § Inbox). Pure functions over
// a note record; the served inbox is covered over HTTP by
// `tests/voice_notes_users.rs`.
// ---------------------------------------------------------------------------

fn note_record(
    transcript: Option<&str>,
    priority: ah_voice::NoteInboxPriority,
) -> crate::voice_notes::NoteRecord {
    crate::voice_notes::NoteRecord {
        id: "0f8c2a4e-1111-4c3b-9d0e-2a1b3c4d5e6f".to_string(),
        captured_at: "2026-12-07T10:00:00Z".parse().expect("time"),
        received_at: "2026-12-07T10:00:05Z".parse().expect("time"),
        surface: "phone-app".to_string(),
        context: None,
        transcript: transcript.map(str::to_string),
        transcription_error: transcript.is_none().then(|| "no provider".to_string()),
        redactions: 0,
        status: crate::voice_notes::NoteStatus::Unreviewed,
        audio_kept: true,
        user: None,
        inbox_priority: priority,
    }
}

#[test]
fn a_notes_item_is_note_and_its_id_without_a_session_at_its_stored_priority() {
    let (candidate, context) = note_item(note_record(
        Some("rotate the deploy key"),
        ah_voice::NoteInboxPriority::Normal,
    ));
    assert_eq!(candidate.id, "note:0f8c2a4e-1111-4c3b-9d0e-2a1b3c4d5e6f");
    assert!(
        !candidate.id.contains('@'),
        "never read as <session>@<enteredAt>"
    );
    assert_eq!(candidate.session_id, None);
    assert_eq!(candidate.kind, Kind::UnreviewedNote);
    assert_eq!(candidate.priority, SessionPriority::Normal);
    assert_eq!(
        candidate.entered_at,
        "2026-12-07T10:00:00Z".parse::<DateTime<Utc>>().unwrap()
    );
    assert!(candidate.warmth.is_none());
    assert!(context.session.is_none() && context.status.is_none());
    let note = context.note.expect("the note block");
    assert_eq!(note.excerpt.as_deref(), Some("rotate the deploy key"));
    assert_eq!(note.surface, "phone-app");
    // The claims and the scheduler read no session from it.
    assert_eq!(crate::inbox_claims::item_session(&candidate.id), None);
}

#[test]
fn a_notes_item_is_named_by_its_note_before_how_long_it_waited() {
    let now: DateTime<Utc> = "2026-12-07T12:00:00Z".parse().unwrap();
    let wire = |transcript| {
        let (candidate, context) =
            note_item(note_record(transcript, ah_voice::NoteInboxPriority::Low));
        let ranked = ah_inbox::rank([candidate], &ah_inbox::SelectorConfig::default(), now);
        wire_item(ranked.into_iter().next().expect("ranked"), context)
    };
    let heard = wire(Some("rotate the deploy key"));
    assert_eq!(
        heard.explanation,
        "Note · rotate the deploy key · waiting 2 hours"
    );
    assert!(heard.session.is_none());
    assert_eq!(
        heard.kind,
        ah_rest_api_contract::InboxItemKind::UnreviewedNote
    );
    let failed = wire(None);
    assert_eq!(
        failed.explanation,
        "Note · couldn't transcribe · waiting 2 hours"
    );
    assert_eq!(failed.note.expect("note").excerpt, None);
}

#[test]
fn a_notes_excerpt_is_its_transcripts_start_at_most_120_characters() {
    assert_eq!(
        note_excerpt("  rotate \n the   key "),
        Some("rotate the key".to_string())
    );
    assert_eq!(note_excerpt("   "), None);
    let long = "word ".repeat(60);
    let excerpt = note_excerpt(&long).expect("excerpt");
    assert!(excerpt.chars().count() <= ah_rest_api_contract::INBOX_NOTE_EXCERPT_CHARS);
    assert!(
        excerpt.ends_with('…') && !excerpt.ends_with(" …"),
        "{excerpt}"
    );
    let exact = "x".repeat(120);
    assert_eq!(note_excerpt(&exact), Some(exact.clone()));
    // Characters, not bytes: a multi-byte transcript is cut on a boundary.
    let wide = "ж".repeat(200);
    assert_eq!(note_excerpt(&wide).expect("excerpt").chars().count(), 120);
}

/// NI-AREQ3 (approved 2026-12-10): a turn that ends on an expired login is a
/// wait of its own kind, `login_expired`. The recorder parks it with the
/// `SessionAwaitingInputKind` refinement and publishes `waiting_on_operator`
/// with `reason: "login_expired"`. Like a question it outlives the agent
/// (only `cancelled` and `reclaimed` dismiss it) and is released by a resume
/// or by a published state other than `waiting_on_operator` and `ended`. The
/// session view names it as `state_reason`.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Session-Activity-States.md#an-expired-login
#[test]
fn test_ni_areq3_an_expired_login_is_its_own_wait_and_outlives_the_agent() {
    let published = |offset: u64, state: &str, reason: Option<&str>| {
        let reason = reason.map(|r| format!(r#","reason":"{r}""#)).unwrap_or_default();
        SessionEvent::session_activity_observation(
            ah_agent_activity::STATE_EVENT,
            format!(
                r#"{{"state":"{state}","source":"claude-task-ledger","since":{}{reason}}}"#,
                at(offset)
            ),
            at(offset),
        )
    };
    let mut expired = vec![published(10, "waiting_on_operator", Some("login_expired"))];
    expired.extend(SessionEvent::awaiting_input_pair(
        "claude-stop-hook",
        AwaitingInputKind::LoginExpired,
        at(10),
    ));

    let fold = WaitFold::of(&expired);
    let waiting = fold.waiting().expect("an expired login waits on the operator");
    assert_eq!(waiting.kind, Kind::LoginExpired);
    assert_eq!(waiting.since, time(10));

    // The session view names the wait's reason; an ended turn names its own.
    let mut activity = ah_rest_api_contract::SessionActivity::default();
    fold.project(&mut activity, Some(&SessionStatus::Running));
    assert_eq!(activity.state.as_deref(), Some("waiting_on_operator"));
    assert_eq!(activity.state_reason.as_deref(), Some("login_expired"));
    assert!(activity.awaiting_input);
    let mut activity = ah_rest_api_contract::SessionActivity::default();
    WaitFold::of([&parked(10)]).project(&mut activity, Some(&SessionStatus::Running));
    assert_eq!(activity.state_reason.as_deref(), Some("ended_turn"));
    let mut activity = ah_rest_api_contract::SessionActivity::default();
    WaitFold::of([&parked(10), &published(11, "working", None)])
        .project(&mut activity, Some(&SessionStatus::Running));
    assert_eq!(activity.state_reason, None, "no wait, no reason");

    // It outlives the agent's exit and the statuses that only say so, as a
    // question does; a turn end would end on `completed`.
    for exit in [
        SessionStatus::Stopped,
        SessionStatus::Interrupted,
        SessionStatus::Completed,
        SessionStatus::Failed,
        SessionStatus::Finished,
    ] {
        let mut events = expired.clone();
        events.push(published(20, "ended", None));
        events.push(status(21, exit.clone()));
        let fold = WaitFold::of(&events);
        assert_eq!(
            fold.waiting().map(|w| w.kind),
            Some(Kind::LoginExpired),
            "an expired login then {exit:?}"
        );
        assert!(fold.waiting_in(Some(&exit)).is_some(), "in {exit:?}");
    }
    for dismissal in [SessionStatus::Cancelled, SessionStatus::Reclaimed] {
        let mut events = expired.clone();
        events.push(status(21, dismissal.clone()));
        assert!(WaitFold::of(&events).waiting().is_none(), "{dismissal:?}");
    }

    // Credential rotation resumes the session: the resume, or the restored
    // agent's own state, releases the wait.
    let mut resumed = expired.clone();
    resumed.push(SessionEvent::session_resumed(
        SessionDeliverer::System,
        at(30),
    ));
    assert!(WaitFold::of(&resumed).waiting().is_none());
    let mut working = expired.clone();
    working.push(published(30, "working", None));
    assert!(WaitFold::of(&working).waiting().is_none());

    // A refinement that names an expired login after a plain turn end's park
    // is the more specific wait, and the kind survives a later plain park.
    let mut refined = vec![parked(10)];
    refined.extend(SessionEvent::awaiting_input_pair(
        "claude-stop-hook",
        AwaitingInputKind::LoginExpired,
        at(11),
    ));
    refined.push(parked(12));
    assert_eq!(
        WaitFold::of(&refined).waiting().map(|w| w.kind),
        Some(Kind::LoginExpired)
    );
}

/// A minimal stored session for the `async_feedback` placement tests.
fn feedback_session(id: &str) -> Session {
    serde_json::from_value(serde_json::json!({
        "id": id,
        "task": {"prompt": "Pick an audience", "attachments": {}, "labels": {}},
        "agent": {"agent": {"software": "claude", "version": "latest"}},
        "runtime": {"type": "local"},
        "workspace": {"snapshotProvider": "git", "mountPath": "/w"},
        "vcs": {"repoUrl": null, "branch": null, "commit": null},
        "status": "running",
        "createdAt": "2026-12-11T00:00:00Z",
        "updatedAt": "2026-12-11T00:00:00Z",
        "links": {"self": "", "events": "", "logs": ""},
    }))
    .expect("a minimal session")
}

fn feedback_request(
    request_id: &str,
    since: DateTime<Utc>,
    origin: FeedbackOrigin,
) -> FeedbackItem {
    FeedbackItem {
        request_id: request_id.to_string(),
        since,
        question: format!("question {request_id}"),
        origin,
        tags: Vec::new(),
    }
}

/// An item already listed for `session` (its wait), with the request it holds.
fn listed_wait(
    session: &Session,
    since: DateTime<Utc>,
    request_id: Option<&str>,
) -> (InboxCandidate, ItemContext) {
    let id = format!("{}@{}", session.id, since.timestamp_millis());
    let candidate = InboxCandidate {
        id,
        session_id: Some(session.id.clone()),
        kind: Kind::BlockedQuestion,
        priority: SessionPriority::Normal,
        entered_at: since,
        warmth: None,
        live_blocking: false,
    };
    let context = ItemContext {
        session: Some(summary(session)),
        question: None,
        cache_warmth: None,
        request_id: request_id.map(str::to_string),
        status: Some(session.status.clone()),
        manager_role: None,
        manager: None,
        budget: None,
        security: None,
        areq: None,
        command: None,
        last_message: None,
        note: None,
        call: None,
        task: None,
        rotation: None,
        question_payload: None,
    };
    (candidate, context)
}

fn place(
    listed: Vec<(InboxCandidate, ItemContext)>,
    feedback: Vec<FeedbackItem>,
) -> (Vec<InboxCandidate>, HashMap<String, ItemContext>) {
    let mut candidates = Vec::new();
    let mut contexts = HashMap::new();
    for (candidate, context) in listed {
        contexts.insert(candidate.id.clone(), context);
        candidates.push(candidate);
    }
    place_feedback_items(feedback, &mut candidates, &mut contexts);
    (candidates, contexts)
}

/// A request with a session is `<sessionId>@<createdAt ms>` at the session's
/// priority, with no warmth (its agent keeps working), carrying its question
/// and `requestId`.
///
/// Fails if the id is not the session and the creation time, or if the item
/// gets a warmth that would boost it.
#[test]
fn an_async_feedback_item_is_its_session_and_creation_time() {
    let session = feedback_session("s-1");
    let since = time(10);
    let (candidates, contexts) = place(
        Vec::new(),
        vec![feedback_request(
            "7",
            since,
            FeedbackOrigin::Session(Box::new(session.clone())),
        )],
    );
    assert_eq!(candidates.len(), 1);
    let item = &candidates[0];
    assert_eq!(item.id, format!("s-1@{}", since.timestamp_millis()));
    assert_eq!(item.kind, Kind::AsyncFeedback);
    assert_eq!(item.session_id.as_deref(), Some("s-1"));
    assert!(item.warmth.is_none(), "its agent keeps working");
    let context = &contexts[&item.id];
    assert_eq!(context.request_id.as_deref(), Some("7"));
    assert_eq!(context.question.as_deref(), Some("question 7"));
    assert!(context.task.is_none());
    assert_eq!(crate::inbox_claims::item_session(&item.id), Some("s-1"));
}

/// A request created in the millisecond of another item of its session takes
/// the next free millisecond, and keeps the `<sessionId>@<ms>` form (q8).
///
/// Fails if two items share an id (one would overwrite the other's context),
/// or if the moved id no longer names its session.
#[test]
fn an_async_feedback_item_never_shares_an_id_with_its_sessions_items() {
    let session = feedback_session("s-1");
    let since = time(10);
    let ms = since.timestamp_millis();
    let (candidates, _) = place(
        vec![listed_wait(&session, since, None)],
        vec![
            feedback_request(
                "7",
                since,
                FeedbackOrigin::Session(Box::new(session.clone())),
            ),
            feedback_request(
                "8",
                since,
                FeedbackOrigin::Session(Box::new(session.clone())),
            ),
        ],
    );
    let ids: Vec<&str> = candidates.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            format!("s-1@{ms}"),
            format!("s-1@{}", ms + 1),
            format!("s-1@{}", ms + 2)
        ]
    );
}

/// A request the session is held on is already the session's item, whose
/// `requestId` names it, and is not listed again (q8); a request of another
/// session with the same id is.
///
/// Fails if a held request is listed twice.
#[test]
fn a_request_its_session_is_held_on_is_listed_once() {
    let held = feedback_session("s-1");
    let other = feedback_session("s-2");
    let (candidates, _) = place(
        vec![listed_wait(&held, time(5), Some("7"))],
        vec![
            feedback_request(
                "7",
                time(10),
                FeedbackOrigin::Session(Box::new(held.clone())),
            ),
            feedback_request(
                "7",
                time(10),
                FeedbackOrigin::Session(Box::new(other.clone())),
            ),
        ],
    );
    let feedback: Vec<&str> = candidates
        .iter()
        .filter(|item| item.kind == Kind::AsyncFeedback)
        .map(|item| item.session_id.as_deref().unwrap_or_default())
        .collect();
    assert_eq!(feedback, ["s-2"]);
}

/// A request with no session is `feedback:<requestId>`, at the default
/// priority, with no session and its task in its place; its explanation is
/// named by the task.
///
/// Fails if it is given a session, an id `item_session` reads one from, or no
/// task.
#[test]
fn a_request_with_no_session_is_a_feedback_item_with_its_task() {
    let (candidates, contexts) = place(
        Vec::new(),
        vec![feedback_request(
            "9",
            time(10),
            FeedbackOrigin::Task("task-1".to_string(), Some("Ship the release".to_string())),
        )],
    );
    let item = &candidates[0];
    assert_eq!(item.id, "feedback:9");
    assert!(item.session_id.is_none());
    assert_eq!(item.priority, SessionPriority::Normal);
    assert_eq!(crate::inbox_claims::item_session(&item.id), None);
    let context = &contexts["feedback:9"];
    assert!(context.session.is_none());
    assert_eq!(
        context.task,
        Some(("task-1".to_string(), Some("Ship the release".to_string())))
    );
    assert_eq!(
        sessionless_name(context).as_deref(),
        Some("Feedback · Ship the release")
    );
}

// ---------------------------------------------------------------------------
// Native questions (operator, 2026-12-18, R94)

/// The three events a recorder's native-TUI park emits for `request`.
fn native_park(offset: u64, request: &str, prompt: &str) -> [SessionEvent; 3] {
    [
        SessionEvent::session_awaiting_input(request, at(offset)),
        SessionEvent::agent_question(
            request,
            SessionAgentQuestionKind::SingleChoice,
            prompt,
            &[
                ah_rest_api_contract::SessionAgentQuestionOption {
                    id: Some("opt-1".into()),
                    label: "Rebase".into(),
                    ..Default::default()
                },
                ah_rest_api_contract::SessionAgentQuestionOption {
                    id: Some("opt-2".into()),
                    label: "Merge".into(),
                    ..Default::default()
                },
            ],
            at(offset),
        ),
        SessionEvent::session_awaiting_input_kind(
            request,
            AwaitingInputKind::QuestionPending,
            at(offset),
        ),
    ]
}

/// A native park whose question is a terminal transcript row (a recorder
/// that predates the picker recognizer's positive-proof rule parked a
/// finished turn's footer, a usage-limit notice, a background-task notice)
/// is undone: the session keeps the wait it had, an ended turn, and no
/// blocked question is listed, even after the agent exits.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Session-Activity-States.md#native-questions-need-positive-proof
#[test]
fn test_r94_a_transcript_row_parked_as_a_native_question_is_undone() {
    for footer in [
        "✻ Worked for 4s · done Monday 4:36 AM",
        "⎿  You've hit your weekly limit · resets Dec 18 at 8pm (UTC)",
        "✻ Sautéed for 0s · done 12:54 AM",
        "⏺ 6 background shell command tasks didn't finish before the previous session ended.",
    ] {
        let mut events = vec![parked(1)];
        events.extend(native_park(5, "s:native-question:3", footer));
        events.push(status(9, SessionStatus::Interrupted));
        let fold = WaitFold::of(&events);
        let waiting = fold.waiting().expect("the turn end stays");
        assert_eq!(waiting.kind, Kind::EndedTurn, "{footer}");
        assert_eq!(waiting.request_id.as_deref(), Some("claude-stop-hook"));
        assert_eq!(waiting.since, time(1));
        // Without an earlier wait, the park leaves none.
        let fold = WaitFold::of(&native_park(5, "s:native-question:4", footer));
        assert!(fold.waiting().is_none(), "{footer}");
    }
    // A genuine question parks as before, and outlives its agent.
    let mut events = vec![parked(1)];
    events.extend(native_park(5, "s:native-question:5", "Rebase or merge?"));
    events.push(status(9, SessionStatus::Interrupted));
    let waiting = WaitFold::of(&events).waiting().cloned().expect("question");
    assert_eq!(waiting.kind, Kind::BlockedQuestion);
    assert_eq!(waiting.question.as_deref(), Some("Rebase or merge?"));
    assert_eq!(waiting.request_id.as_deref(), Some("s:native-question:5"));
}

/// A turn that ended after a native question says the agent moved on: the
/// wait becomes that ended turn, so a question no longer on screen does not
/// stay listed. A question asked over a control protocol is left alone.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Session-Activity-States.md#native-questions-need-positive-proof
#[test]
fn test_r94_a_later_turn_end_retires_a_native_question() {
    let mut events = native_park(5, "s:native-question:1", "Rebase or merge?").to_vec();
    events.push(parked(20));
    let waiting = WaitFold::of(&events).waiting().cloned().expect("turn end");
    assert_eq!(waiting.kind, Kind::EndedTurn);
    assert_eq!(waiting.request_id.as_deref(), Some("claude-stop-hook"));
    assert_eq!(waiting.question, None);
    assert_eq!(waiting.since, time(20));
    // A protocol question (`q-1`) keeps its wait through a turn end.
    let fold = WaitFold::of([&question(5, "Which one?"), &parked(20)]);
    assert_eq!(fold.waiting().map(|w| w.kind), Some(Kind::BlockedQuestion));
}

/// `blockingLive` is a blocked question of a running agent only, and the
/// payload carries the agent's own options and whether it was native.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#live-blocking-questions
#[test]
fn test_r94_blocking_live_and_question_payload() {
    assert!(blocks_live(Kind::BlockedQuestion, &SessionStatus::Running));
    for status in [
        SessionStatus::Stopped,
        SessionStatus::Interrupted,
        SessionStatus::Completed,
        SessionStatus::Failed,
        SessionStatus::Cancelled,
        SessionStatus::Paused,
    ] {
        assert!(!blocks_live(Kind::BlockedQuestion, &status), "{status:?}");
    }
    assert!(!blocks_live(Kind::EndedTurn, &SessionStatus::Running));
    assert!(!blocks_live(Kind::AsyncFeedback, &SessionStatus::Running));

    let [_, asked, _] = native_park(5, "s:native-question:7", "Rebase or merge?");
    let SessionEvent::AgentQuestion(asked) = asked else {
        panic!("a question event");
    };
    let payload = question_payload_of(&asked);
    assert_eq!(payload.prompt, "Rebase or merge?");
    assert_eq!(payload.kind, SessionAgentQuestionKind::SingleChoice);
    assert!(!payload.multi_select);
    assert!(payload.native);
    let ids: Vec<_> = payload.options.iter().map(|o| o.id.as_deref()).collect();
    assert_eq!(ids, [Some("opt-1"), Some("opt-2")]);
    let json = serde_json::to_value(&payload).expect("json");
    assert_eq!(json["multiSelect"], false);
    assert_eq!(json["options"][1]["label"], "Merge");
}

/// The fleet merge puts a live blocking question first, whichever server it
/// is on and whatever its level.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#live-blocking-questions
#[test]
fn test_r94_fleet_merge_puts_a_live_blocking_question_first() {
    let local = served(
        vec![wire("l-urgent", SessionPriority::Urgent, None, 50)],
        None,
    );
    let mut live = wire("h-live", SessionPriority::Low, None, 1);
    live.kind = InboxItemKind::BlockedQuestion;
    live.blocking_live = true;
    let hub = served(
        vec![live, wire("h-high", SessionPriority::High, None, 20)],
        None,
    );
    let inbox = merge_fleet_inboxes(local, vec![("hub".to_string(), Ok(hub))]);
    assert_eq!(merged_ids(&inbox), ["hub:h-live", "l-urgent", "hub:h-high"]);
}
