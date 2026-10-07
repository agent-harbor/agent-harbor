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
use std::time::{Duration, Instant};

const PROMPT: &str = "Editor M2 manager kickoff: presence changes mid task";
const ASSERTION_ID: &str = "ide-task-presence-change";
const TITLE: &str = "Presence route switch";
const EXPECTED_FILE: &str = ".ah/notifications/route.txt";
const EXPECTED_ROUTE: &str = "Notifications routed to: Telegram";
// The real AgentHarbor executor history exposes the route-change evidence and
// terminal supervisor observation; the pre-switch Slack assertion belongs to
// the static scenario fixture, not the daemon task-history projection.
const REQUIRED_HISTORY_SNIPPETS: &[&str] =
    &["Telegram", "route.txt", "Supervisor observed Telegram"];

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
    // Only the Neovim page object fails when the task never reaches
    // `completed`; Emacs's `agent-harbor-e2e--wait-state` returns the last
    // state it saw on timeout, and the vscode-contract state hard-codes
    // "completed". Requiring the terminal status here holds all three
    // surfaces to the Neovim contract.
    task_status_until(&harness, &posted.task_id, "completed").await?;
    let history =
        task_history_until(&harness, &posted.task_id, 3, REQUIRED_HISTORY_SNIPPETS).await?;
    ensure!(
        history.session_ids.len() == 5,
        "the one-pass manager/implementation/coordinator/reviewer/supervisor \
         pipeline must not retry: {:?}",
        history.session_ids
    );
    ensure!(
        history.decoded_text.contains("notification_route=telegram"),
        "daemon history did not record the telegram channel route evidence: {:?}",
        history.decoded_text
    );

    let daemon_sessions = task_sessions(&harness, &posted.task_id).await?;

    let editor_states = ["emacs", "neovim"];
    for editor in editor_states {
        // Each editor drives its own page-object harness, converges on the
        // presence-route timeline, and runs an internal post-convergence
        // stabilisation loop before emitting its snapshot. Under full-workspace
        // load, however, the daemon's parent-session count can still be draining
        // sub-agent fan-out when that internal window ends, leaving the panel a
        // few events behind the settled daemon history — which
        // `history_matching_panel_snapshot` (correctly) refuses to accept as a
        // match. Re-capture the editor state until the panel's selected-session
        // count converges with the settled daemon history, bounded by a generous
        // deadline that fits under the nextest `host-interactive-e2e` slow-timeout.
        // A fresh capture always re-runs the editor's own convergence +
        // stabilisation loop, so each retry lets the panel catch up to whatever
        // the daemon has settled on.
        let (panel, history) = converge_editor_panel(&harness, &posted.task_id, editor).await?;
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

/// Capture EDITOR's panel snapshot and the matching settled daemon history,
/// re-running the editor harness until the two converge.
///
/// A single editor capture can finish its internal stabilisation window while
/// the daemon's parent session is still absorbing the last sub-agent fan-out
/// burst, leaving `panel_count < daemon_count`. That is unrecoverable for the
/// *already-captured* panel snapshot (`history_matching_panel_snapshot` rightly
/// bails on `daemon_count > panel_count`), so we discard that capture and run a
/// fresh one — each fresh run re-converges and re-stabilises against the latest
/// daemon state, so once the daemon itself has quiesced the panel matches on the
/// next capture. The deadline is generous so a loaded host still converges while
/// staying inside the nextest `host-interactive-e2e` slow-timeout for this suite
/// (two editors plus the vscode-contract path are exercised serially, so the
/// per-editor budget must leave the others room under the group ceiling).
async fn converge_editor_panel(
    harness: &ScenarioHarness,
    task_id: &str,
    editor: &str,
) -> Result<(SidePanel, TaskHistoryBySession)> {
    let deadline = Instant::now() + Duration::from_secs(90);
    let mut last_error: Option<anyhow::Error>;
    loop {
        let raw = match editor {
            "emacs" => run_emacs_task_state(harness, task_id, EXPECTED_FILE).await?,
            "neovim" => {
                run_neovim_task_state_for_harness(
                    harness,
                    task_id,
                    EXPECTED_FILE,
                    &["notification_route=telegram"],
                )
                .await?
            }
            _ => unreachable!("presence-change editor list is exhaustive"),
        };
        let panel =
            SidePanel::from_value(raw).with_context(|| format!("parsing {editor} state"))?;
        match try_history_matching_panel_snapshot(harness, task_id, editor, &panel).await? {
            Ok(history) => return Ok((panel, history)),
            Err(err) => {
                // Panel fell behind the settled daemon history; re-capture so the
                // editor re-converges against the latest daemon state.
                last_error = Some(err);
            }
        }
        if Instant::now() >= deadline {
            return Err(last_error.unwrap_or_else(|| {
                anyhow::anyhow!("{editor} panel never converged with daemon history")
            }));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Wait (briefly) for the settled daemon history whose selected-session count
/// equals PANEL's rendered timeline count. Returns `Ok(Err(..))` when the panel
/// is irrecoverably behind the daemon (so the caller can re-capture), and
/// `Err(..)` only for hard REST failures.
async fn try_history_matching_panel_snapshot(
    harness: &ScenarioHarness,
    task_id: &str,
    editor: &str,
    panel: &SidePanel,
) -> Result<std::result::Result<TaskHistoryBySession, anyhow::Error>> {
    let selected_session = match panel.selected_session_id.as_deref() {
        Some(session) => session,
        None => {
            return Ok(Err(anyhow::anyhow!(
                "{editor} panel did not expose a selected session"
            )));
        }
    };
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
            return Ok(Ok(history));
        }
        if daemon_count > panel.activity_timeline.event_count || Instant::now() >= deadline {
            return Ok(Err(anyhow::anyhow!(
                "{editor} panel snapshot did not match current daemon history for selected session {selected_session}: panel_count={}, daemon_count={}, daemon_counts={:?}, cards={:?}",
                panel.activity_timeline.event_count,
                daemon_count,
                history.event_count_by_session,
                panel.activity_timeline.cards
            )));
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
        panel.focused_task.status.as_deref() == Some("completed"),
        "{editor} focused task status should be completed, got {:?}",
        panel.focused_task.status
    );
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
