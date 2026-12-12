// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The full recorder's daemon projection numbers the session's account
//! handoff into its event stream (FM2 Spec Changes records 20 and 22;
//! `ah_server::producer_account_handoff`).

use std::time::Duration;

use ah_rest_api_contract::types::SessionEvent;
use ah_rest_server::ahr_events::events_ahr_path;

use super::{InProcDaemon, make_inproc_client, wait_for_event_count};

/// FM2 Spec Changes records 20 and 22, for a launch on this machine
/// recorded by the full recorder: its daemon projection numbers the
/// session's account handoff into the event stream, read from the
/// session's row in the daemon database (`AH_DAEMON_DB_PATH`, as the
/// launch's environment names it), after `SessionStarted` and, when the
/// row changed during the turn, before the tool result that follows the
/// change. The daemon's recording then replays to the row's handoff: a
/// row bound to an account with an exposure, and a row with no account
/// (the empty handoff). An unchanged handoff is not numbered again.
///
/// No mocks: a real SQLite daemon database, the production projection and
/// session client, and the in-process daemon's real recording aggregator
/// over a real IPC socket.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn the_full_recorders_stream_carries_the_rows_account_handoff() {
    use ah_local_db::{SessionRecord, SessionStore, TenantContext};
    let env = InProcDaemon::new();
    let db_path = env._tmp.path().join("daemon.sqlite");
    let db = ah_local_db::Database::open_sqlite_path(&db_path, &ah_local_db::PoolConfig::default())
        .await
        .expect("the daemon database");
    let store = SessionStore::for_database(&db, &TenantContext::default());
    let mut bound = ah_domain_types::SessionAccountAffinity {
        effective_allowed_accounts: Some(vec!["corp-a".to_string(), "corp-b".to_string()]),
        history_exposed_repositories: vec!["api".to_string()],
        ..Default::default()
    };
    bound.bind(
        "corp-a",
        Some("anthropic".to_string()),
        ah_domain_types::AccountLineageReason::Initial,
        1,
    );
    for id in ["sess-handoff-bound", "sess-handoff-none"] {
        store
            .insert(&SessionRecord::new(id, "running", "2026-12-05T08:00:00Z"))
            .await
            .expect("insert the session row");
    }
    assert!(
        store
            .record_account_affinity("sess-handoff-bound", &bound)
            .await
            .expect("record the affinity")
    );
    let previous = std::env::var_os("AH_DAEMON_DB_PATH");
    // The test is serialised on `env`: no other test reads the
    // environment while it changes.
    std::env::set_var("AH_DAEMON_DB_PATH", &db_path);

    let input = |text: &str| {
        SessionEvent::UserInput(ah_rest_api_contract::SessionUserInputEvent {
            content: text.as_bytes().to_vec(),
            input_type: b"text".to_vec(),
            user_id: None,
            user_name: None,
            timestamp: 2,
        })
    };
    let result = |id: &str| {
        SessionEvent::ToolResult(ah_rest_api_contract::SessionToolResultEvent {
            tool_name: b"Bash".to_vec(),
            tool_output: b"ok".to_vec(),
            tool_execution_id: id.as_bytes().to_vec(),
            status: ah_rest_api_contract::SessionToolStatus::Completed,
            exit_code: 0,
            output_metrics_json: None,
            pipeline_stages_json: None,
            timestamp: 3,
        })
    };
    let finance = ah_domain_types::DataSourceGovernance {
        source: "directory:finance".to_string(),
        allowed_providers: None,
        allowed_accounts: Some(vec!["corp-a".to_string()]),
    };
    let mut outcomes = Vec::new();
    for (id, grows) in [("sess-handoff-bound", true), ("sess-handoff-none", false)] {
        let mut forwarder =
            super::super::DaemonEventForwarder::new(make_inproc_client(&env, id), None);
        forwarder.send(SessionEvent::session_started(1));
        forwarder.send(input("hello"));
        if grows {
            // A tool reads a governed data source in another process: the
            // row's governing set grows, which no event announces.
            assert!(
                store.record_data_source_read(id, &finance).await.expect("the read is recorded")
            );
        }
        forwarder.send(result("call-1"));
        forwarder.send(result("call-2"));
        forwarder.close().await.expect("close");
        let expected = if grows { 6 } else { 5 };
        let events = wait_for_event_count(
            &events_ahr_path(&env.recordings_dir, id),
            expected,
            Duration::from_secs(10),
        )
        .await;
        let row = store.account_affinity(id).await.unwrap().expect("the row");
        outcomes.push((id, events, row, grows));
    }
    match previous {
        Some(value) => std::env::set_var("AH_DAEMON_DB_PATH", value),
        None => std::env::remove_var("AH_DAEMON_DB_PATH"),
    }

    for (id, events, row, grows) in outcomes {
        let kinds: Vec<&str> = events
            .iter()
            .map(|event| match event {
                SessionEvent::SessionStarted(_) => "started",
                SessionEvent::SessionAccountHandoff(_) => "handoff",
                SessionEvent::UserInput(_) => "input",
                SessionEvent::ToolResult(_) => "result",
                _ => "other",
            })
            .collect();
        let expected_kinds = if grows {
            vec!["started", "handoff", "input", "handoff", "result", "result"]
        } else {
            vec!["started", "handoff", "input", "result", "result"]
        };
        assert_eq!(
            kinds.iter().filter(|kind| **kind != "other").copied().collect::<Vec<_>>(),
            expected_kinds,
            "{id}: written at start and before the content the change let in"
        );
        assert_eq!(
            ah_rest_api_contract::replay_account_handoff(&events),
            Some(ah_rest_api_contract::SwitchOsAccountHandoff::from_affinity(
                &row
            )),
            "{id}: the recording replays to the row's handoff"
        );
    }
}
