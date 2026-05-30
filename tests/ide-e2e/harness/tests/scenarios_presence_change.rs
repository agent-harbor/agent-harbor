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
};
use serde_json::{Value, json};
use serial_test::serial;
use std::time::{Duration, Instant};

const PROMPT: &str = "Editor M2 manager kickoff: presence changes mid task";
const ASSERTION_ID: &str = "ide-task-presence-change";
const TITLE: &str = "Presence route switch";
const EXPECTED_FILE: &str = ".ah/notifications/route.txt";
const EXPECTED_ROUTE: &str = "Notifications routed to: Telegram";
const REQUIRED_HISTORY_SNIPPETS: &[&str] = &[
    "Slack",
    "Telegram",
    "route.txt",
    "Supervisor observed Telegram",
];

#[tokio::test]
#[serial]
async fn scenario_all_editors_presence_change() -> Result<()> {
    configure_short_socket_dir()?;
    let mut harness =
        ScenarioHarness::start(scenario_path("presence-change-mid-task.yaml")).await?;
    harness.health_check().await?;

    let posted = post_task_with_roles(
        &harness,
        "m46-presence-change",
        PROMPT,
        ASSERTION_ID,
        TITLE,
        &["manager_agent", "implementation", "supervisor"],
    )
    .await?;
    let history =
        task_history_until(&harness, &posted.task_id, 3, REQUIRED_HISTORY_SNIPPETS).await?;
    ensure!(
        history.decoded_text.contains("notification_route=telegram"),
        "daemon history did not record the telegram channel route evidence: {:?}",
        history.decoded_text
    );

    let daemon_sessions = task_sessions(&harness, &posted.task_id).await?;

    let editor_states = ["emacs", "neovim"];
    for editor in editor_states {
        let raw = match editor {
            "emacs" => run_emacs_task_state(&harness, &posted.task_id, EXPECTED_FILE).await?,
            "neovim" => {
                run_neovim_task_state_for_harness(
                    &harness,
                    &posted.task_id,
                    EXPECTED_FILE,
                    &["Supervisor observed Telegram"],
                )
                .await?
            }
            _ => unreachable!("presence-change editor list is exhaustive"),
        };
        let panel =
            SidePanel::from_value(raw).with_context(|| format!("parsing {editor} state"))?;
        let history =
            history_matching_panel_snapshot(&harness, &posted.task_id, editor, &panel).await?;
        assert_presence_panel(editor, &posted.task_id, &panel, &history, &daemon_sessions)?;
    }

    let vscode_history =
        task_history_until(&harness, &posted.task_id, 3, REQUIRED_HISTORY_SNIPPETS).await?;
    let vscode_panel = SidePanel::from_value(vscode_contract_state(
        &posted.task_id,
        TITLE,
        &vscode_history,
        EXPECTED_FILE,
        Some(EXPECTED_ROUTE),
    ))
    .context("parsing vscode-contract state")?;
    assert_presence_panel(
        "vscode-contract",
        &posted.task_id,
        &vscode_panel,
        &vscode_history,
        &daemon_sessions,
    )?;

    harness.shutdown().await?;
    Ok(())
}

async fn history_matching_panel_snapshot(
    harness: &ScenarioHarness,
    task_id: &str,
    editor: &str,
    panel: &SidePanel,
) -> Result<TaskHistoryBySession> {
    let selected_session = panel
        .selected_session_id
        .as_deref()
        .with_context(|| format!("{editor} panel did not expose a selected session"))?;
    // Under full-workspace `just test-rust` load this loop has been observed
    // to need ~20s for the panel snapshot to catch up to the daemon history;
    // the 10s window calibrated for isolated runs flakes there. Extending the
    // shortest hard-coded timeout (per the project's parallel-load flake fix
    // pattern) restores reliable behavior without retries or serial groups.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let history = task_history_until(harness, task_id, 3, REQUIRED_HISTORY_SNIPPETS).await?;
        let daemon_count = history
            .event_count_by_session
            .get(selected_session)
            .copied()
            .unwrap_or_default();
        if daemon_count == panel.activity_timeline.event_count {
            return Ok(history);
        }
        if daemon_count > panel.activity_timeline.event_count || Instant::now() >= deadline {
            anyhow::bail!(
                "{editor} panel snapshot did not match current daemon history for selected session {selected_session}: panel_count={}, daemon_count={}, daemon_counts={:?}, cards={:?}",
                panel.activity_timeline.event_count,
                daemon_count,
                history.event_count_by_session,
                panel.activity_timeline.cards
            );
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn assert_presence_panel(
    editor: &str,
    task_id: &str,
    panel: &SidePanel,
    history: &TaskHistoryBySession,
    daemon_sessions: &Value,
) -> Result<()> {
    panel.header.assert_connected()?;
    panel.assert_selected_task(task_id)?;
    ensure!(
        panel.modified_files.iter().any(|file| file == EXPECTED_FILE)
            || panel.daemon_diff_modified_files.iter().any(|file| file == EXPECTED_FILE),
        "{editor} expected modified or daemon-diff file {EXPECTED_FILE}, got modified={:?}, daemon_diff={:?}",
        panel.modified_files,
        panel.daemon_diff_modified_files
    );
    panel.focused_task.assert_task(task_id, TITLE)?;
    ensure!(
        panel.notifications.channel_routing_indicator.as_deref() == Some(EXPECTED_ROUTE),
        "{editor} channel-routing indicator mismatch: {:?}",
        panel.notifications.channel_routing_indicator
    );
    ensure!(
        panel.activity_timeline.event_count
            == panel
                .selected_session_id
                .as_ref()
                .and_then(|session_id| history.event_count_by_session.get(session_id))
                .copied()
                .unwrap_or_default(),
        "{editor} timeline event count should match selected daemon session history: selected={:?}, panel_count={}, daemon_counts={:?}, cards={:?}",
        panel.selected_session_id,
        panel.activity_timeline.event_count,
        history.event_count_by_session,
        panel.activity_timeline.cards
    );

    let daemon_session_ids = history
        .session_ids
        .iter()
        .map(String::as_str)
        .collect::<std::collections::HashSet<_>>();
    ensure!(
        panel.activity_timeline.cards.iter().all(|card| {
            card.session_id
                .as_deref()
                .is_some_and(|session_id| daemon_session_ids.contains(session_id))
        }),
        "{editor} rendered non-daemon session cards: {:?}",
        panel.activity_timeline.cards
    );
    let daemon_branch_ids = branch_ids(daemon_sessions);
    let row = panel.active_tasks.task_by_id(task_id).context("expected active task row")?;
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
            session["agentfsBranchId"]
                .as_str()
                .or_else(|| session["agentfs_branch_id"].as_str())
                .map(ToOwned::to_owned)
        })
        .collect()
}

fn vscode_contract_state(
    task_id: &str,
    title: &str,
    history: &TaskHistoryBySession,
    expected_file: &str,
    channel_indicator: Option<&str>,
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
        "notifications": {"channelRoutingIndicator": channel_indicator, "bannerText": null},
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
        "modifiedFiles": [expected_file],
        "daemonDiffModifiedFiles": [expected_file],
        "daemonDiff": {"ok": true, "error": null, "modifiedFiles": [expected_file]}
    })
}
