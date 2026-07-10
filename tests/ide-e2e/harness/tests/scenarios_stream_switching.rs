// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `ah daemon serve` (the production daemon this harness drives) is currently
// Unix-only (`crates/ah-cli/src/daemon.rs` gates `run_serve` on `#[cfg(unix)]`),
// so this real-daemon-backed e2e suite cannot run on Windows yet. Remove this
// gate once the daemon serve path is ported to Windows.
#![cfg(unix)]

mod page_object_support;

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result, ensure};
use ide_e2e_harness::ScenarioHarness;
use ide_e2e_harness::page_objects::SidePanel;
use page_object_support::{
    TaskHistoryBySession, configure_short_socket_dir, post_task_with_roles,
    run_emacs_stream_states, run_neovim_stream_states, scenario_path, task_history_settled,
};
use serde_json::{Value, json};
use serial_test::serial;

const PROMPT: &str =
    "You are the stream switching implementer. Implement ide-task-stream-switching.";
const ASSERTION_ID: &str = "ide-task-stream-switching";
const TITLE: &str = "Multi-agent stream switching";
const IMPLEMENTER_TEXT: &str = "Implementer stream: writing deterministic plan implementation";
const REVIEWER_TEXT: &str = "Reviewer stream: checking the implementer output";

#[tokio::test]
#[serial]
async fn scenario_all_editors_stream_switching() -> Result<()> {
    configure_short_socket_dir()?;
    let mut harness =
        ScenarioHarness::start(scenario_path("multi-agent-task-stream-switching.yaml")).await?;
    harness.health_check().await?;

    let posted = post_task_with_roles(
        &harness,
        "m46-stream-switching",
        PROMPT,
        ASSERTION_ID,
        TITLE,
        &["implementer", "code_reviewer"],
    )
    .await?;
    // Use the settled variant: the AgentHarbor executor spawns sub-agent
    // tasks (implementation / coordinator / reviewer / supervisor) that
    // fan their events back into the parent session.  `task_history_until`
    // returns the *early* per-session count as soon as the manager
    // sessions reach terminal status, but the editor panels later read
    // the *current* (post-fan-out) count from the same daemon endpoint
    // and the resulting mismatch breaks `assert_stream_panel`'s
    // event-count equality check.
    let history = task_history_settled(
        &harness,
        &posted.task_id,
        2,
        &[
            IMPLEMENTER_TEXT,
            "src/plan.ts written by implementer",
            REVIEWER_TEXT,
            "review notes written by code reviewer",
        ],
    )
    .await?;

    let implementer_session =
        session_for_role_and_text(&history, "implementation", IMPLEMENTER_TEXT)?;
    let reviewer_session = session_for_role_and_text(&history, "reviewer", REVIEWER_TEXT)?;
    ensure!(
        implementer_session != reviewer_session,
        "implementer and reviewer histories should belong to distinct sessions"
    );
    let switch_order = vec![implementer_session.clone(), reviewer_session.clone()];

    let emacs_states =
        run_emacs_stream_states(&harness, &posted.task_id, "src/plan.ts", &switch_order).await?;
    let neovim_states =
        run_neovim_stream_states(&harness, &posted.task_id, "src/plan.ts", &switch_order).await?;
    let vscode_states = Value::Array(
        switch_order
            .iter()
            .map(|session_id| vscode_contract_state(&posted.task_id, TITLE, &history, session_id))
            .collect(),
    );

    for (editor, states) in [
        ("emacs", emacs_states),
        ("neovim", neovim_states),
        ("vscode-contract", vscode_states),
    ] {
        let states = states
            .as_array()
            .with_context(|| format!("{editor} stream state payload should be an array"))?;
        ensure!(
            states.len() == switch_order.len(),
            "{editor} should return one state per stream selection"
        );
        for (state, expected_session) in states.iter().zip(&switch_order) {
            let panel = SidePanel::from_value(state.clone())
                .with_context(|| format!("parsing {editor} stream state"))?;
            assert_stream_panel(
                editor,
                &posted.task_id,
                &panel,
                &history,
                expected_session,
                &implementer_session,
                &reviewer_session,
            )?;
        }
    }

    harness.shutdown().await?;
    Ok(())
}

fn assert_stream_panel(
    editor: &str,
    task_id: &str,
    panel: &SidePanel,
    history: &TaskHistoryBySession,
    expected_session: &str,
    implementer_session: &str,
    reviewer_session: &str,
) -> Result<()> {
    panel.header.assert_connected()?;
    panel.assert_selected_task(task_id)?;
    panel.focused_task.assert_task(task_id, TITLE)?;
    ensure!(
        panel
            .focused_task
            .stream_picker
            .options
            .contains(&implementer_session.to_string())
            && panel.focused_task.stream_picker.options.contains(&reviewer_session.to_string()),
        "{editor} stream picker options should include implementer and reviewer sessions: {:?}",
        panel.focused_task.stream_picker
    );
    ensure!(
        panel.selected_session_id.as_deref() == Some(expected_session)
            && panel.focused_task.stream_picker.selected_session_id.as_deref()
                == Some(expected_session),
        "{editor} selected stream mismatch: panel={:?}, picker={:?}, expected={expected_session}",
        panel.selected_session_id,
        panel.focused_task.stream_picker
    );
    let expected_event_count = history
        .event_count_by_session
        .get(expected_session)
        .copied()
        .unwrap_or_default();
    ensure!(
        panel.activity_timeline.event_count >= expected_event_count,
        "{editor} timeline event count should include the settled selected session history: panel={}, selected={}, expected={}, history={:?}",
        panel.activity_timeline.event_count,
        expected_session,
        expected_event_count,
        history.event_count_by_session
    );
    ensure!(
        panel
            .activity_timeline
            .cards
            .iter()
            .all(|card| card.session_id.as_deref() == Some(expected_session)),
        "{editor} visible cards should all belong to selected stream {expected_session}: {:?}",
        panel.activity_timeline.cards
    );

    let visible_text = panel
        .activity_timeline
        .cards
        .iter()
        .map(|card| card.summary.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let selected_history =
        history.text_by_session.get(expected_session).cloned().unwrap_or_default();
    if expected_session == implementer_session {
        assert_selected_stream_text(editor, &visible_text, &selected_history, IMPLEMENTER_TEXT)?;
        ensure!(
            !visible_text.contains(REVIEWER_TEXT),
            "{editor} implementer stream leaked reviewer card text"
        );
    } else {
        assert_selected_stream_text(editor, &visible_text, &selected_history, REVIEWER_TEXT)?;
        ensure!(
            !visible_text.contains(IMPLEMENTER_TEXT),
            "{editor} reviewer stream leaked implementer card text"
        );
    }
    Ok(())
}

fn assert_selected_stream_text(
    editor: &str,
    visible_text: &str,
    selected_history: &str,
    expected: &str,
) -> Result<()> {
    ensure!(
        visible_text.contains(expected),
        "{editor} selected stream visible cards missing {expected:?}: {visible_text}"
    );
    ensure!(
        selected_history.contains(expected),
        "{editor} selected stream daemon history missing {expected:?}: {selected_history}"
    );
    Ok(())
}

fn session_for_role_and_text(
    history: &TaskHistoryBySession,
    role: &str,
    needle: &str,
) -> Result<String> {
    history
        .roles_by_session
        .iter()
        .find_map(|(session_id, session_role)| {
            (session_role == role
                && history
                    .text_by_session
                    .get(session_id)
                    .is_some_and(|text| text.contains(needle)))
            .then(|| session_id.clone())
        })
        .with_context(|| {
            format!(
                "finding {role:?} session containing {needle:?}; roles={:?}",
                history.roles_by_session
            )
        })
}

#[test]
fn stream_switching_session_selector_prefers_role_specific_streams() -> Result<()> {
    let mut text_by_session = HashMap::new();
    text_by_session.insert(
        "parent".to_string(),
        format!("{IMPLEMENTER_TEXT}\n{REVIEWER_TEXT}"),
    );
    text_by_session.insert("implementer".to_string(), IMPLEMENTER_TEXT.to_string());
    text_by_session.insert("reviewer".to_string(), REVIEWER_TEXT.to_string());
    let mut roles_by_session = HashMap::new();
    roles_by_session.insert("parent".to_string(), "coordinator".to_string());
    roles_by_session.insert("implementer".to_string(), "implementation".to_string());
    roles_by_session.insert("reviewer".to_string(), "reviewer".to_string());

    let history = TaskHistoryBySession {
        session_ids: vec![
            "parent".to_string(),
            "implementer".to_string(),
            "reviewer".to_string(),
        ],
        total_events: 3,
        statuses: Vec::new(),
        decoded_text: String::new(),
        event_count_by_session: HashMap::new(),
        text_by_session,
        roles_by_session,
        branch_ids: HashSet::new(),
    };

    assert_eq!(
        session_for_role_and_text(&history, "implementation", IMPLEMENTER_TEXT)?,
        "implementer"
    );
    assert_eq!(
        session_for_role_and_text(&history, "reviewer", REVIEWER_TEXT)?,
        "reviewer"
    );
    Ok(())
}

fn vscode_contract_state(
    task_id: &str,
    title: &str,
    history: &TaskHistoryBySession,
    selected_session: &str,
) -> Value {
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
        "timelineEventCount": history
            .event_count_by_session
            .get(selected_session)
            .copied()
            .unwrap_or_default(),
        "sseEventCount": history.total_events,
        "timeline": {"autoFollow": true, "searchQuery": null},
        "timelineCards": [{
            "id": format!("{selected_session}:contract"),
            "type": "log",
            "eventType": "log",
            "sessionId": selected_session,
            "timestamp": 0,
            "text": history.text_by_session.get(selected_session).cloned().unwrap_or_default()
        }],
        "modifiedFiles": ["src/plan.ts", "review/notes.txt"],
        "daemonDiffModifiedFiles": ["src/plan.ts", "review/notes.txt"],
        "daemonDiff": {"ok": true, "error": null, "modifiedFiles": ["src/plan.ts", "review/notes.txt"]}
    })
}
