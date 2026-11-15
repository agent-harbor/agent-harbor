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
    TaskHistoryBySession, TaskStatusPoll, classify_task_status, configure_short_socket_dir,
    create_feedback_request, post_task_with_roles, post_task_with_roles_and_feedback_gate,
    respond_feedback, run_emacs_scenario_surface_state, run_emacs_stream_states,
    run_emacs_stream_states_after_status, run_neovim_scenario_surface_state,
    run_neovim_stream_states, run_neovim_stream_states_after_status, scenario_path,
    task_history_observing, task_sessions, task_status_until, write_feedback_gate_config,
};
use serde_json::{Value, json};
use serial_test::serial;

// M46 saturation audit table.
//
// Original M2 library:
// - single-task-impl-then-review.yaml
// - feedback-request-immediate-response.yaml
// - feedback-request-delayed-response.yaml
// - presence-change-mid-task.yaml
// - two-milestone-with-fleet.yaml
// - branch-switch-with-change-manifest.yaml
// - cross-task-preview.yaml
// - remote-branch-import.yaml
//
// M46 additions:
// - multi-agent-task-stream-switching.yaml
// - long-running-task-with-checkpoints.yaml
// - heartbeat-late-response.yaml
const SCENARIOS: &[ScenarioCase] = &[
    ScenarioCase {
        file: "single-task-impl-then-review.yaml",
        lineage: ScenarioLineage::OriginalM2,
        prompt: "Editor M2 manager kickoff: single task implementation then review",
        assertion_id: "ide-task-single-001",
        title: "Implement greeting helper",
        expected_status: "completed",
        roles: &[
            "manager_agent",
            "implementation",
            "coordinator",
            "reviewer",
            "supervisor",
        ],
        expected_file: Some("src/lib.rs"),
        history_snippets: &["src/lib.rs", "Review approved", "Supervisor marked"],
        surface_snippets: &[],
        feedback: None,
        stream_checks: &[],
    },
    ScenarioCase {
        file: "feedback-request-immediate-response.yaml",
        lineage: ScenarioLineage::OriginalM2,
        prompt: "Editor M2 manager kickoff: immediate feedback request",
        assertion_id: "ide-task-feedback-immediate",
        title: "Immediate feedback approval",
        expected_status: "completed",
        roles: &["manager_agent", "implementation", "supervisor"],
        expected_file: Some(".ah/feedback/immediate-response.txt"),
        history_snippets: &[
            "feedback-immediate-001",
            "Approved from editor reply overlay",
            "immediate editor approval",
        ],
        surface_snippets: &[],
        feedback: Some(FeedbackCase {
            id: "feedback-immediate-001",
            gate_name: "immediate-response-gate",
            response_text: "Approved from editor reply overlay",
            question: "Approve the immediate feedback request?",
        }),
        stream_checks: &[],
    },
    ScenarioCase {
        file: "feedback-request-delayed-response.yaml",
        lineage: ScenarioLineage::OriginalM2,
        prompt: "Editor M2 manager kickoff: delayed feedback request",
        assertion_id: "ide-task-feedback-delayed",
        title: "Delayed feedback approval",
        expected_status: "completed",
        roles: &["manager_agent", "implementation", "supervisor"],
        expected_file: Some(".ah/feedback/delayed-response.txt"),
        history_snippets: &[
            "feedback-delayed-001",
            "Approved after checking the diff",
            "completed ide-task-feedback-delayed",
        ],
        surface_snippets: &[],
        feedback: Some(FeedbackCase {
            id: "feedback-delayed-001",
            gate_name: "delayed-response-gate",
            response_text: "Approved after checking the diff",
            question: "Approve after checking the delayed feedback request?",
        }),
        stream_checks: &[],
    },
    ScenarioCase {
        file: "presence-change-mid-task.yaml",
        lineage: ScenarioLineage::OriginalM2,
        prompt: "Editor M2 manager kickoff: presence changes mid task",
        assertion_id: "ide-task-presence-change",
        title: "Presence route switch",
        expected_status: "completed",
        roles: &["manager_agent", "implementation", "supervisor"],
        expected_file: None,
        history_snippets: &["Telegram", "notification_route=telegram"],
        surface_snippets: &[],
        feedback: None,
        stream_checks: &[],
    },
    ScenarioCase {
        file: "two-milestone-with-fleet.yaml",
        lineage: ScenarioLineage::OriginalM2,
        prompt: "Editor M2 manager kickoff: two milestones with fleet",
        assertion_id: "ide-task-two-milestone-fleet",
        title: "Two milestones with fleet",
        expected_status: "completed",
        roles: &[
            "manager_agent",
            "implementation",
            "supervisor",
            "coordinator",
            "reviewer",
        ],
        expected_file: Some("src/farewell.txt"),
        history_snippets: &[
            "src/greeting.txt",
            "src/farewell.txt",
            "milestone_m1_completed",
        ],
        surface_snippets: &[],
        feedback: None,
        stream_checks: &[],
    },
    ScenarioCase {
        file: "branch-switch-with-change-manifest.yaml",
        lineage: ScenarioLineage::OriginalM2,
        prompt: "Editor M2 manager kickoff: branch switch with change manifest",
        assertion_id: "ide-task-branch-a",
        title: "Branch A theme",
        expected_status: "completed",
        roles: &["manager_agent", "implementation", "supervisor"],
        expected_file: Some("src/theme.ts"),
        history_snippets: &["blue", "green", "change manifest"],
        surface_snippets: &[],
        feedback: None,
        stream_checks: &[],
    },
    ScenarioCase {
        file: "cross-task-preview.yaml",
        lineage: ScenarioLineage::OriginalM2,
        prompt: "Editor M2 manager kickoff: cross task preview",
        assertion_id: "ide-task-preview-focused",
        title: "Focused implementation",
        expected_status: "completed",
        roles: &["manager_agent", "implementation", "reviewer"],
        expected_file: Some("README.md"),
        history_snippets: &["README.md", "branch-preview-task config.txt"],
        surface_snippets: &[],
        feedback: None,
        stream_checks: &[],
    },
    ScenarioCase {
        file: "remote-branch-import.yaml",
        lineage: ScenarioLineage::OriginalM2,
        prompt: "Editor M2 manager kickoff: remote branch import",
        assertion_id: "ide-task-remote-import",
        title: "Remote branch import",
        expected_status: "completed",
        roles: &["manager_agent", "implementation", "supervisor"],
        expected_file: None,
        history_snippets: &["ah fs import", "imports/remote.txt", "hash-checked"],
        surface_snippets: &[],
        feedback: None,
        stream_checks: &[],
    },
    ScenarioCase {
        file: "multi-agent-task-stream-switching.yaml",
        lineage: ScenarioLineage::M46Addition,
        prompt: "You are the stream switching implementer. Implement ide-task-stream-switching.",
        assertion_id: "ide-task-stream-switching",
        title: "Multi-agent stream switching",
        expected_status: "completed",
        roles: &["implementation", "coordinator", "reviewer", "supervisor"],
        expected_file: Some("src/plan.ts"),
        history_snippets: &[
            "Implementer stream: writing deterministic plan implementation",
            "Reviewer stream: checking the implementer output",
        ],
        surface_snippets: &[],
        feedback: None,
        stream_checks: &[
            StreamCheck {
                session_text: "Implementer stream: writing deterministic plan implementation",
                surface_snippets: &[
                    "Implementer stream: writing deterministic plan implementation",
                    "src/plan.ts written by implementer",
                ],
            },
            StreamCheck {
                session_text: "Reviewer stream: checking the implementer output",
                surface_snippets: &[
                    "Reviewer stream: checking the implementer output",
                    "review notes written by code reviewer",
                ],
            },
        ],
    },
    ScenarioCase {
        file: "long-running-task-with-checkpoints.yaml",
        lineage: ScenarioLineage::M46Addition,
        prompt: "Editor M46 checkpoint kickoff: run the long task through checkpoints",
        assertion_id: "ide-task-checkpoints",
        title: "Long running checkpoints",
        expected_status: "completed",
        roles: &["implementation", "supervisor"],
        expected_file: None,
        history_snippets: &[
            "checkpoint_design_complete",
            "checkpoint_implementation_complete",
            "checkpoint_review_complete",
            "Checkpoint phase 3 complete",
        ],
        surface_snippets: &[],
        feedback: None,
        stream_checks: &[
            StreamCheck {
                session_text: "Checkpoint phase 1 complete",
                surface_snippets: &["Checkpoint phase 1 complete", "Checkpoint phase 2 complete"],
            },
            StreamCheck {
                session_text: "Checkpoint phase 3 complete",
                surface_snippets: &["Checkpoint phase 3 complete"],
            },
        ],
    },
    ScenarioCase {
        file: "heartbeat-late-response.yaml",
        lineage: ScenarioLineage::M46Addition,
        prompt: "Editor M46 heartbeat kickoff: continue after a late response",
        assertion_id: "ide-task-heartbeat-late-response",
        title: "Heartbeat late response",
        expected_status: "completed",
        roles: &["implementation", "supervisor"],
        expected_file: None,
        history_snippets: &[
            "heartbeat pending response",
            "Late response arrived after heartbeat",
            "heartbeat recovery",
        ],
        surface_snippets: &[],
        feedback: None,
        stream_checks: &[
            StreamCheck {
                session_text: "heartbeat pending response",
                surface_snippets: &["heartbeat pending response"],
            },
            StreamCheck {
                session_text: "Late response arrived after heartbeat",
                surface_snippets: &["Late response arrived after heartbeat"],
            },
        ],
    },
];

#[test]
fn scenario_all_editors_saturation_matrix() -> Result<()> {
    assert_saturation_coverage(SCENARIOS)?;
    Ok(())
}

/// `task_status_until` must give up the moment a task reaches a DIFFERENT
/// final status, and must keep waiting through every status a task can still
/// leave.
///
/// The second half is the load-bearing one: `stopping` and `stopped` are on
/// the specified path to `completed`
/// (`specs/REST-Service/API.md:544`), so treating either as final
/// would fail runs that were about to pass.
///
/// Lives here rather than in `page_object_support` because that module is
/// compiled into several test binaries, and a unit test placed there would be
/// built and run once per binary.
#[test]
fn classify_task_status_fails_fast_only_on_final_mismatch() -> Result<()> {
    let cases: &[(&str, &str, TaskStatusPoll)] = &[
        ("completed", "completed", TaskStatusPoll::Reached),
        ("failed", "failed", TaskStatusPoll::Reached),
        ("running", "running", TaskStatusPoll::Reached),
        ("failed", "completed", TaskStatusPoll::UnexpectedFinal),
        ("cancelled", "completed", TaskStatusPoll::UnexpectedFinal),
        ("completed", "failed", TaskStatusPoll::UnexpectedFinal),
        ("queued", "completed", TaskStatusPoll::Pending),
        ("running", "completed", TaskStatusPoll::Pending),
        ("stopping", "completed", TaskStatusPoll::Pending),
        ("stopped", "completed", TaskStatusPoll::Pending),
        ("interrupted", "completed", TaskStatusPoll::Pending),
        ("", "completed", TaskStatusPoll::Pending),
    ];
    for (observed, expected, want) in cases {
        let got = classify_task_status(observed, expected);
        ensure!(
            got == *want,
            "classify_task_status({observed:?}, {expected:?}) returned {got:?}, expected {want:?}"
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn scenario_original_m2_saturation_matrix() -> Result<()> {
    run_saturation_cases(ScenarioLineage::OriginalM2).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn scenario_m46_additions_saturation_matrix() -> Result<()> {
    run_saturation_cases(ScenarioLineage::M46Addition).await
}

async fn run_saturation_cases(lineage: ScenarioLineage) -> Result<()> {
    configure_short_socket_dir()?;

    let mut observed = Vec::new();
    for case in SCENARIOS.iter().filter(|case| case.lineage == lineage) {
        let outcome = run_scenario_case(case).await.with_context(|| {
            format!(
                "saturation case failed for {} ({:?})",
                case.file, case.lineage
            )
        })?;
        observed.push(outcome);
    }

    assert_saturation_runtime_coverage(lineage, &observed)?;
    Ok(())
}

fn assert_saturation_coverage(cases: &[ScenarioCase]) -> Result<()> {
    ensure!(
        cases.len() == 11,
        "M46 saturation matrix must cover exactly 11 scenarios, got {}",
        cases.len()
    );
    let observed_files =
        cases.iter().map(|case| case.file).collect::<std::collections::HashSet<_>>();
    ensure!(
        observed_files.len() == cases.len(),
        "M46 saturation matrix recorded duplicate scenario files"
    );
    ensure!(
        cases.iter().filter(|case| case.lineage == ScenarioLineage::OriginalM2).count() == 8,
        "M46 saturation matrix must cover the eight original M2 scenarios"
    );
    ensure!(
        cases.iter().filter(|case| case.lineage == ScenarioLineage::M46Addition).count() == 3,
        "M46 saturation matrix must cover the three M46 scenarios"
    );
    Ok(())
}

fn assert_saturation_runtime_coverage(
    lineage: ScenarioLineage,
    observed: &[ObservedCoverage],
) -> Result<()> {
    let expected = match lineage {
        ScenarioLineage::OriginalM2 => 8,
        ScenarioLineage::M46Addition => 3,
    };

    ensure!(
        observed.len() == expected,
        "M46 saturation runtime matrix for {lineage:?} must cover {expected} scenarios, got {observed:?}"
    );
    ensure!(
        observed.iter().all(|outcome| outcome.lineage == lineage),
        "M46 saturation runtime matrix for {lineage:?} recorded unexpected lineage: {observed:?}"
    );
    let observed_files = observed
        .iter()
        .map(|outcome| outcome.file)
        .collect::<std::collections::HashSet<_>>();
    ensure!(
        observed_files.len() == observed.len(),
        "M46 saturation runtime matrix for {lineage:?} recorded duplicate scenario files: {observed:?}"
    );
    Ok(())
}

async fn run_scenario_case(case: &ScenarioCase) -> Result<ObservedCoverage> {
    let mut harness = ScenarioHarness::start(scenario_path(case.file)).await?;
    harness.health_check().await?;

    let evidence_name = format!("m46-saturation-{}", case.assertion_id);
    let posted = if case.feedback.is_some() {
        post_task_with_roles_and_feedback_gate(
            &harness,
            &evidence_name,
            case.prompt,
            case.assertion_id,
            case.title,
            case.roles,
        )
        .await?
    } else {
        post_task_with_roles(
            &harness,
            &evidence_name,
            case.prompt,
            case.assertion_id,
            case.title,
            case.roles,
        )
        .await?
    };

    if let Some(feedback) = case.feedback {
        let history = task_history_observing(&harness, &posted.task_id, 1, &[feedback.id], false)
            .await
            .with_context(|| format!("waiting for feedback setup {}", feedback.id))?;
        let session_id = session_for_text(&history, feedback.id)
            .or_else(|_| history.session_ids.last().cloned().context("feedback session id"))?;
        let created = create_feedback_request(
            &harness,
            &posted.task_id,
            &session_id,
            "confirmation",
            feedback.question,
        )
        .await?;
        let feedback_id = created["id"].as_str().context("created feedback id")?;
        write_feedback_gate_config(
            &posted.workspace_path,
            feedback.gate_name,
            &harness,
            &posted.task_id,
            feedback_id,
            feedback.response_text,
            60_000,
        )?;
        respond_feedback(
            &harness,
            &posted.task_id,
            feedback_id,
            feedback.response_text,
        )
        .await?;
    }

    let required_history_snippets = required_history_snippets(case);
    let history = task_history_observing(
        &harness,
        &posted.task_id,
        1,
        &required_history_snippets,
        false,
    )
    .await?;
    task_status_until(&harness, &posted.task_id, case.expected_status).await?;

    let emacs = run_emacs_scenario_surface_state(
        &harness,
        &posted.task_id,
        case.expected_status,
        case.expected_file,
        case.surface_snippets,
    )
    .await?;
    let emacs_sessions = task_sessions(&harness, &posted.task_id).await?;
    assert_surface_panel(
        "emacs",
        case,
        &posted.task_id,
        &emacs,
        &history,
        &emacs_sessions,
    )?;

    let neovim = run_neovim_scenario_surface_state(
        &harness,
        &posted.task_id,
        case.expected_status,
        case.expected_file,
        case.surface_snippets,
    )
    .await?;
    let neovim_sessions = task_sessions(&harness, &posted.task_id).await?;
    assert_surface_panel(
        "neovim",
        case,
        &posted.task_id,
        &neovim,
        &history,
        &neovim_sessions,
    )?;

    let vscode = vscode_contract_state(case, &posted.task_id, &history);
    let vscode_sessions = task_sessions(&harness, &posted.task_id).await?;
    assert_surface_panel(
        "vscode-contract",
        case,
        &posted.task_id,
        &vscode,
        &history,
        &vscode_sessions,
    )?;

    assert_stream_checks(case, &harness, &posted.task_id, &history).await?;

    harness.shutdown().await?;
    Ok(ObservedCoverage {
        file: case.file,
        lineage: case.lineage,
    })
}

fn assert_surface_panel(
    editor: &str,
    case: &ScenarioCase,
    task_id: &str,
    raw: &Value,
    history: &TaskHistoryBySession,
    sessions: &Value,
) -> Result<()> {
    let panel = SidePanel::from_value(raw.clone()).with_context(|| format!("parsing {editor}"))?;
    panel.header.assert_connected()?;
    panel.assert_selected_task(task_id)?;
    panel.focused_task.assert_task(task_id, case.title)?;
    ensure!(
        panel.focused_task.status.as_deref() == Some(case.expected_status),
        "{editor} status mismatch for {}: {:?}",
        case.file,
        panel.focused_task.status
    );
    if let Some(expected_file) = case.expected_file {
        ensure!(
            panel.modified_files.iter().any(|file| file == expected_file)
                || panel.daemon_diff_modified_files.iter().any(|file| file == expected_file),
            "{editor} expected modified or daemon-diff file {expected_file}, got modified={:?}, daemon_diff={:?}",
            panel.modified_files,
            panel.daemon_diff_modified_files
        );
    }

    let visible_text = visible_timeline_text(&panel);
    for snippet in case.surface_snippets {
        ensure!(
            visible_text.contains(snippet),
            "{editor} visible timeline for {} missing {snippet:?}: {visible_text}",
            case.file
        );
    }
    for snippet in case.history_snippets {
        ensure!(
            history.decoded_text.contains(snippet),
            "{editor} daemon history for {} missing {snippet:?}",
            case.file
        );
    }

    let daemon_session_ids = session_ids(sessions);
    ensure!(
        panel.activity_timeline.cards.iter().all(|card| {
            card.session_id
                .as_deref()
                .is_some_and(|session_id| daemon_session_ids.contains(session_id))
        }),
        "{editor} rendered non-daemon session cards for {}: {:?}",
        case.file,
        panel.activity_timeline.cards
    );
    let row = panel.active_tasks.task_by_id(task_id).context("expected active task row")?;
    ensure!(
        row.session_ids
            .iter()
            .all(|session_id| daemon_session_ids.contains(session_id.as_str())),
        "{editor} row session ids for {} should be daemon-backed: row={:?}, daemon={daemon_session_ids:?}",
        case.file,
        row.session_ids
    );

    let daemon_branch_ids = branch_ids(sessions);
    ensure!(
        daemon_branch_ids.is_empty()
            || daemon_branch_ids
                .iter()
                .all(|branch| row.branch_ids.iter().any(|rendered| rendered == branch)),
        "{editor} branch ids for {} should match daemon sessions: row={:?}, daemon={daemon_branch_ids:?}",
        case.file,
        row.branch_ids
    );
    Ok(())
}

async fn assert_stream_checks(
    case: &ScenarioCase,
    harness: &ScenarioHarness,
    task_id: &str,
    history: &TaskHistoryBySession,
) -> Result<()> {
    if case.stream_checks.is_empty() {
        return Ok(());
    }
    let session_ids = case
        .stream_checks
        .iter()
        .map(|check| session_for_text(history, check.session_text))
        .collect::<Result<Vec<_>>>()?;
    let emacs_states = if let Some(expected_file) = case.expected_file {
        run_emacs_stream_states(harness, task_id, expected_file, &session_ids).await?
    } else {
        let session_texts =
            case.stream_checks.iter().map(|check| check.session_text).collect::<Vec<_>>();
        run_emacs_stream_states_after_status(
            harness,
            task_id,
            case.expected_status,
            &session_ids,
            &session_texts,
        )
        .await?
    };
    assert_stream_state_array("emacs", case, &emacs_states, &session_ids)?;

    let neovim_states = if let Some(expected_file) = case.expected_file {
        run_neovim_stream_states(harness, task_id, expected_file, &session_ids).await?
    } else {
        run_neovim_stream_states_after_status(harness, task_id, case.expected_status, &session_ids)
            .await?
    };
    assert_stream_state_array("neovim", case, &neovim_states, &session_ids)?;
    Ok(())
}

fn assert_stream_state_array(
    editor: &str,
    case: &ScenarioCase,
    states: &Value,
    session_ids: &[String],
) -> Result<()> {
    let states = states
        .as_array()
        .with_context(|| format!("{editor} stream state payload should be an array"))?;
    ensure!(
        states.len() == case.stream_checks.len(),
        "{editor} stream state count mismatch for {}",
        case.file
    );
    for ((state, check), session_id) in states.iter().zip(case.stream_checks).zip(session_ids) {
        let panel = SidePanel::from_value(state.clone())
            .with_context(|| format!("parsing {editor} stream"))?;
        ensure!(
            panel.selected_session_id.as_deref() == Some(session_id.as_str()),
            "{editor} selected stream mismatch for {}: {:?}, expected {session_id}",
            case.file,
            panel.selected_session_id
        );
        let visible = visible_timeline_text(&panel);
        for snippet in check.surface_snippets {
            ensure!(
                visible.contains(snippet),
                "{editor} selected stream for {} missing {snippet:?}: {visible}",
                case.file
            );
        }
    }
    Ok(())
}

fn vscode_contract_state(
    case: &ScenarioCase,
    task_id: &str,
    history: &TaskHistoryBySession,
) -> Value {
    let selected_session = history
        .text_by_session
        .iter()
        .find_map(|(session_id, text)| {
            case.surface_snippets
                .iter()
                .all(|snippet| text.contains(snippet))
                .then(|| session_id.clone())
        })
        .or_else(|| history.session_ids.last().cloned());
    let timeline_cards = selected_session
        .as_ref()
        .map(|session_id| {
            vec![json!({
                "id": format!("{session_id}:m46-saturation-contract"),
                "type": "log",
                "eventType": "log",
                "sessionId": session_id,
                "timestamp": 0,
                "text": history.text_by_session.get(session_id).cloned().unwrap_or_default()
            })]
        })
        .unwrap_or_default();
    let modified_files = case.expected_file.into_iter().collect::<Vec<_>>();
    json!({
        "daemon": {"state": "connected", "endpoint": "vscode-contract", "error": null},
        "header": {"newTaskButtonVisible": true},
        "tasks": [{
            "id": task_id,
            "status": case.expected_status,
            "title": case.title,
            "sessionIds": history.session_ids,
            "branchIds": history.branch_ids.iter().collect::<Vec<_>>(),
            "selected": true
        }],
        "activeTasks": {"filter": null, "count": 1, "dropdownAvailable": true},
        "focusedTask": {
            "title": case.title,
            "status": case.expected_status,
            "taskId": task_id,
            "agentCount": history.session_ids.len(),
            "streamOptions": history.session_ids,
            "actionRow": ["share", "reply", "new-task"],
            "branchId": history.branch_ids.iter().next()
        },
        "selectedTaskId": task_id,
        "selectedSessionId": selected_session,
        "selectedBranchId": history.branch_ids.iter().next(),
        "focusedTitle": case.title,
        "focusedStatus": case.expected_status,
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
        "timelineCards": timeline_cards,
        "modifiedFiles": modified_files,
        "daemonDiffModifiedFiles": modified_files,
        "daemonDiff": {"ok": true, "error": null, "modifiedFiles": modified_files}
    })
}

/// Find the session that PRODUCED `needle`.
///
/// A task's parent session mirrors every child event back out wrapped in a
/// `sub_agent` envelope (`crates/ah-local-db/src/models.rs:1422-1456`), so its
/// decoded text is a superset of every sub-session's and matches any needle a
/// child produced. Scanning `text_by_session` — a `HashMap` whose order is
/// randomized per process — therefore returned the parent about as often as
/// the session that actually spoke, and a feedback request filed against the
/// parent of an `engine: agent-harbor` task is filed against the loop driver
/// rather than against the agent waiting on the answer.
///
/// Prefer a sub-session, which the task sessions endpoint reports with a role
/// other than `startup` (`crates/ah-rest-server/src/handlers/tasks.rs:3909`),
/// and walk `session_ids` in order so the choice is reproducible. Fall back to
/// the first match in that same order, which keeps scenarios whose sessions
/// carry no role working exactly as before.
fn session_for_text(history: &TaskHistoryBySession, needle: &str) -> Result<String> {
    let matches = history
        .session_ids
        .iter()
        .filter(|session_id| {
            history
                .text_by_session
                .get(*session_id)
                .is_some_and(|text| text.contains(needle))
        })
        .collect::<Vec<_>>();
    matches
        .iter()
        .find(|session_id| {
            history.roles_by_session.get(**session_id).is_some_and(|role| role != "startup")
        })
        .or_else(|| matches.first())
        .map(|session_id| (*session_id).clone())
        .with_context(|| format!("finding session containing {needle:?}"))
}

fn required_history_snippets(case: &ScenarioCase) -> Vec<&'static str> {
    let mut snippets = Vec::new();
    for snippet in case.history_snippets {
        push_unique_snippet(&mut snippets, snippet);
    }
    for check in case.stream_checks {
        push_unique_snippet(&mut snippets, check.session_text);
        for snippet in check.surface_snippets {
            push_unique_snippet(&mut snippets, snippet);
        }
    }
    snippets
}

fn push_unique_snippet(snippets: &mut Vec<&'static str>, candidate: &'static str) {
    if !snippets.contains(&candidate) {
        snippets.push(candidate);
    }
}

fn visible_timeline_text(panel: &SidePanel) -> String {
    panel
        .activity_timeline
        .cards
        .iter()
        .map(|card| {
            if card.expanded_body == card.summary {
                card.summary.clone()
            } else {
                format!("{}\n{}", card.summary, card.expanded_body)
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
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

fn session_ids(sessions: &Value) -> std::collections::HashSet<&str> {
    sessions
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|session| session["id"].as_str())
        .collect()
}

#[derive(Debug)]
struct ScenarioCase {
    file: &'static str,
    lineage: ScenarioLineage,
    prompt: &'static str,
    assertion_id: &'static str,
    title: &'static str,
    expected_status: &'static str,
    roles: &'static [&'static str],
    expected_file: Option<&'static str>,
    history_snippets: &'static [&'static str],
    surface_snippets: &'static [&'static str],
    feedback: Option<FeedbackCase>,
    stream_checks: &'static [StreamCheck],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScenarioLineage {
    OriginalM2,
    M46Addition,
}

#[derive(Debug, Clone, Copy)]
struct FeedbackCase {
    id: &'static str,
    gate_name: &'static str,
    response_text: &'static str,
    question: &'static str,
}

#[derive(Debug, Clone, Copy)]
struct StreamCheck {
    session_text: &'static str,
    surface_snippets: &'static [&'static str],
}

#[derive(Debug)]
struct ObservedCoverage {
    file: &'static str,
    lineage: ScenarioLineage,
}
