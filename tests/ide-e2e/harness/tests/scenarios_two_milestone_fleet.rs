// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `ah daemon serve` (the production daemon this harness drives) is currently
// Unix-only (`crates/ah-cli/src/daemon.rs` gates `run_serve` on `#[cfg(unix)]`),
// so this real-daemon-backed e2e suite cannot run on Windows yet. Remove this
// gate once the daemon serve path is ported to Windows.
#![cfg(unix)]

mod page_object_support;

use anyhow::{Context, Result, ensure};
use ide_e2e_harness::ScenarioHarness;
use ide_e2e_harness::page_objects::SidePanel;
use page_object_support::{
    TaskHistoryBySession, configure_short_socket_dir, post_task_with_roles, run_emacs_task_state,
    run_neovim_task_state_for_harness, scenario_path, task_history_until, task_sessions,
    task_status_until,
};
use serde_json::{Value, json};
use serial_test::serial;

const PROMPT: &str = "Editor M2 manager kickoff: two milestones with fleet";
const ASSERTION_ID: &str = "ide-task-two-milestone-fleet";
const TITLE: &str = "Two milestones with fleet";
const EXPECTED_FILES: &[&str] = &["src/greeting.txt", "src/farewell.txt"];

#[tokio::test]
#[serial]
async fn scenario_all_editors_two_milestone_fleet() -> Result<()> {
    configure_short_socket_dir()?;
    let mut harness =
        ScenarioHarness::start(scenario_path("two-milestone-with-fleet.yaml")).await?;
    harness.health_check().await?;

    let posted = post_task_with_roles(
        &harness,
        "m46-two-milestone-fleet",
        PROMPT,
        ASSERTION_ID,
        TITLE,
        &[
            "manager_agent",
            "implementation",
            "supervisor",
            "coordinator",
            "reviewer",
        ],
    )
    .await?;
    // Snapshot only once the task is final.
    //
    // The editor halves cannot enforce this themselves: Emacs's
    // `agent-harbor-e2e--wait-state` returns the last state it saw when its
    // own wait times out, and the vscode-contract state hard-codes
    // "completed", so without this the test could assert a fleet panel
    // against a loop that was still running and a session set that was still
    // growing. Once the task is final the loop-driver process has exited, so
    // the session set below is immutable.
    task_status_until(&harness, &posted.task_id, "completed").await?;
    let history = task_history_until(
        &harness,
        &posted.task_id,
        5,
        &[
            "ah agent followers run -- cargo test -p greeting",
            "ah agent followers run -- cargo test -p farewell",
            "no matched follower hosts",
            "src/greeting.txt",
            "src/farewell.txt",
            "milestone_m0_completed",
            "milestone_m1_completed",
        ],
    )
    .await?;
    ensure!(
        history.session_ids.len() == 5,
        "the one-pass manager/implementation/coordinator/reviewer/supervisor \
         pipeline must not retry: {:?}",
        history.session_ids
    );
    let daemon_sessions = task_sessions(&harness, &posted.task_id).await?;

    let mut editor_states = Vec::new();
    editor_states.push((
        "emacs",
        run_emacs_task_state(&harness, &posted.task_id, "src/farewell.txt").await?,
    ));
    editor_states.push((
        "neovim",
        run_neovim_task_state_for_harness(&harness, &posted.task_id, "src/farewell.txt", &[])
            .await?,
    ));
    editor_states.push((
        "vscode-contract",
        vscode_contract_state(&posted.task_id, TITLE, &history, EXPECTED_FILES),
    ));

    for (editor, raw) in editor_states {
        let panel =
            SidePanel::from_value(raw).with_context(|| format!("parsing {editor} state"))?;
        assert_fleet_panel(editor, &posted.task_id, &panel, &history, &daemon_sessions)?;
    }

    harness.shutdown().await?;
    Ok(())
}

fn assert_fleet_panel(
    editor: &str,
    task_id: &str,
    panel: &SidePanel,
    history: &TaskHistoryBySession,
    daemon_sessions: &Value,
) -> Result<()> {
    panel.header.assert_connected()?;
    panel.assert_selected_task(task_id)?;
    panel.focused_task.assert_task(task_id, TITLE)?;
    ensure!(
        panel.focused_task.status.as_deref() == Some("completed"),
        "{editor} focused task status should be completed, got {:?}",
        panel.focused_task.status
    );
    for file in EXPECTED_FILES {
        panel.assert_modified_file(file)?;
        panel.assert_daemon_diff_file(file)?;
    }
    for status in ["milestone_m0_completed", "milestone_m1_completed"] {
        ensure!(
            history.decoded_text.contains(status),
            "{editor} daemon history missing milestone status {status}: {:?}",
            history.decoded_text
        );
    }
    for snippet in [
        "ah agent followers run -- cargo test -p greeting",
        "ah agent followers run -- cargo test -p farewell",
        "no matched follower hosts",
    ] {
        ensure!(
            history.decoded_text.contains(snippet),
            "{editor} daemon history missing fleet snippet {snippet:?}"
        );
    }

    let row = panel.active_tasks.task_by_id(task_id).context("expected active task row")?;
    let daemon_session_ids = history
        .session_ids
        .iter()
        .map(String::as_str)
        .collect::<std::collections::HashSet<_>>();
    ensure!(
        row.session_ids
            .iter()
            .all(|session_id| daemon_session_ids.contains(session_id.as_str())),
        "{editor} row session ids should be daemon-backed: row={:?}, daemon={daemon_session_ids:?}",
        row.session_ids
    );
    let daemon_branch_ids = branch_ids(daemon_sessions);
    ensure!(
        daemon_branch_ids.is_empty()
            || daemon_branch_ids
                .iter()
                .all(|branch| row.branch_ids.iter().any(|rendered| rendered == branch)),
        "{editor} branch ids should match daemon sessions: row={:?}, daemon={daemon_branch_ids:?}",
        row.branch_ids
    );
    Ok(())
}

fn branch_ids(sessions: &Value) -> Vec<String> {
    sessions
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|session| {
            session["agentharborfsBranchId"]
                .as_str()
                .or_else(|| session["agentharborfs_branch_id"].as_str())
                .map(ToOwned::to_owned)
        })
        .collect()
}

fn vscode_contract_state(
    task_id: &str,
    title: &str,
    history: &TaskHistoryBySession,
    expected_files: &[&str],
) -> Value {
    let selected_session = history.session_ids.last().cloned();
    json!({
        "daemon": {"state": "connected", "endpoint": "vscode-contract", "error": null},
        "header": {"newTaskButtonVisible": true},
        "tasks": [{
            "id": task_id,
            "status": "completed",
            "title": title,
            "sessionIds": history.session_ids,
            "branchIds": history.branch_ids.iter().collect::<Vec<_>>(),
            "selected": true
        }],
        "activeTasks": {"filter": null, "count": 1, "dropdownAvailable": true},
        "focusedTask": {
            "title": title,
            "status": "completed",
            "taskId": task_id,
            "agentCount": history.session_ids.len(),
            "streamOptions": history.session_ids,
            "actionRow": ["share", "reply", "new-task"],
            "branchId": history.branch_ids.iter().next()
        },
        "selectedTaskId": task_id,
        "selectedSessionId": selected_session,
        "selectedBranchId": history.branch_ids.iter().next(),
        "focusedTitle": title,
        "focusedStatus": "completed",
        "pendingFeedbackTaskIds": [],
        "quickActionIds": [],
        "replyRows": 0,
        "replyOverlay": {"visible": false, "popupVisible": false},
        "taskEntry": {"visible": false},
        "notifications": {"channelRoutingIndicator": null, "bannerText": null},
        "accordionCollapsed": false,
        "timelineEventCount": selected_session
            .as_ref()
            .and_then(|session_id| history.event_count_by_session.get(session_id))
            .copied()
            .unwrap_or_default(),
        "sseEventCount": history.total_events,
        "timeline": {"autoFollow": true, "searchQuery": null},
        "timelineCards": selected_session
            .as_ref()
            .map(|session_id| vec![json!({
                "id": format!("{session_id}:contract"),
                "type": "log",
                "eventType": "log",
                "sessionId": session_id,
                "timestamp": 0,
                "text": history.text_by_session.get(session_id).cloned().unwrap_or_default()
            })])
            .unwrap_or_default(),
        "modifiedFiles": expected_files,
        "daemonDiffModifiedFiles": expected_files,
        "daemonDiff": {"ok": true, "error": null, "modifiedFiles": expected_files}
    })
}
