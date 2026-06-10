// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `ah daemon serve` (the production daemon this harness drives) is currently
// Unix-only (`crates/ah-cli/src/daemon.rs` gates `run_serve` on `#[cfg(unix)]`),
// so this real-daemon-backed e2e suite cannot run on Windows yet. Remove this
// gate once the daemon serve path is ported to Windows.
#![cfg(unix)]

mod page_object_support;

use anyhow::Result;
use ide_e2e_harness::ScenarioHarness;
use page_object_support::{
    RealPanelHost, SINGLE_TASK_ASSERTION_ID, SINGLE_TASK_TITLE, all_task_history,
    assert_page_objects_match_daemon, configure_short_socket_dir,
    parse_until_timeline_matches_daemon, post_single_task, scenario_path, task_diff_files,
    task_sessions,
};

#[tokio::test]
async fn test_page_objects_parse_emacs_side_panel() -> Result<()> {
    configure_short_socket_dir()?;
    let mut harness =
        ScenarioHarness::start(scenario_path("single-task-impl-then-review.yaml")).await?;
    harness.health_check().await?;

    let posted = post_single_task(
        &harness,
        "page-object-emacs",
        SINGLE_TASK_ASSERTION_ID,
        SINGLE_TASK_TITLE,
    )
    .await?;
    // Wait for terminal status and EXPECTED_FILE in the diff before driving
    // the elisp page-object so the panel observes a settled task.
    let _initial_daemon = all_task_history(&harness, &posted.task_id).await?;
    let _initial_diff_files = task_diff_files(&harness, &posted.task_id).await?;

    let mut host = RealPanelHost::emacs(&harness, &posted.task_id);
    // Poll the panel and the daemon together until the rendered timeline
    // catches up to the daemon history (sub-agent fan-out keeps appending
    // events asynchronously after the first terminal status, and the panel
    // needs a refresh cycle to render each burst). The panel also queries
    // `/tasks/{id}/diff` during its refresh, and the daemon's diff response
    // keeps mutating as the loop driver promotes untracked phase-output files
    // into git stat, so re-fetch the diff after convergence too.
    let (parsed, daemon) =
        parse_until_timeline_matches_daemon(&mut host, &harness, &posted.task_id).await?;
    let daemon_sessions = task_sessions(&harness, &posted.task_id).await?;
    let daemon_diff_files = task_diff_files(&harness, &posted.task_id).await?;
    assert_page_objects_match_daemon(
        &parsed,
        &posted,
        &daemon,
        &daemon_sessions,
        &daemon_diff_files,
        true,
    )?;

    harness.shutdown().await?;
    Ok(())
}
