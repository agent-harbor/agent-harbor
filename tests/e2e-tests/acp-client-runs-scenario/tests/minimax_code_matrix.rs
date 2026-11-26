// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! MiniMax Code's cells of the ACP matrices (MiniMax Code campaign M11; the
//! multi-turn, advanced and thinking cells are M20).
//!
//! `matrix_simple.rs`, `matrix_tools.rs`, `matrix_multi_turn.rs`,
//! `matrix_advanced.rs` and `matrix_thinking.rs` list `AgentType::MinimaxCode`
//! in their agent vectors, so a full matrix run includes it. These tests run
//! the same cells, one scenario each through the shared
//! [`run_agent_scenario_test`], for MiniMax Code alone, so they can be run
//! while iterating without every other agent's binary. A host without `mcode`
//! records a tracked skip.

use acp_client_runs_scenario::agent_launcher::AgentLauncher;
use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::test_template::run_agent_scenario_test;
use anyhow::Result;
use std::path::PathBuf;

fn scenario(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scenarios/e2e").join(name)
}

fn mcode_available() -> bool {
    tempfile::TempDir::new()
        .map(|dir| AgentLauncher::new(dir.path()).is_agent_available(AgentType::MinimaxCode))
        .unwrap_or(false)
}

/// The `matrix_simple` / `matrix_tools` cell for MiniMax Code on `name`.
async fn cell(name: &str) -> Result<()> {
    if !mcode_available() {
        ci_skip_tracker::skip!(
            "mcode (MiniMax Code) is not on PATH; packaged in \
             milestones/2026-11-23-MiniMax-Code-Integration.milestones.org M15"
        );
    }
    let path = scenario(name);
    assert!(path.is_file(), "scenario {} exists", path.display());
    run_agent_scenario_test(AgentType::MinimaxCode, &path).await
}

#[tokio::test(flavor = "multi_thread")]
async fn minimax_code_matrix_simple_text() -> Result<()> {
    cell("simple_text.yaml").await
}

#[tokio::test(flavor = "multi_thread")]
async fn minimax_code_matrix_tool_read_file() -> Result<()> {
    cell("tool_read_file.yaml").await
}

#[tokio::test(flavor = "multi_thread")]
async fn minimax_code_matrix_tool_write_file() -> Result<()> {
    cell("tool_write_file.yaml").await
}

#[tokio::test(flavor = "multi_thread")]
async fn minimax_code_matrix_tool_terminal() -> Result<()> {
    cell("tool_terminal.yaml").await
}

#[tokio::test(flavor = "multi_thread")]
async fn minimax_code_matrix_multi_turn_basic() -> Result<()> {
    cell("multi_turn_basic.yaml").await
}

#[tokio::test(flavor = "multi_thread")]
async fn minimax_code_matrix_multi_turn_context() -> Result<()> {
    cell("multi_turn_context.yaml").await
}

#[tokio::test(flavor = "multi_thread")]
async fn minimax_code_matrix_file_edits() -> Result<()> {
    cell("file_edits.yaml").await
}

#[tokio::test(flavor = "multi_thread")]
async fn minimax_code_matrix_permissions() -> Result<()> {
    cell("permissions.yaml").await
}

#[tokio::test(flavor = "multi_thread")]
async fn minimax_code_matrix_cancellation() -> Result<()> {
    cell("cancellation.yaml").await
}

#[tokio::test(flavor = "multi_thread")]
async fn minimax_code_matrix_mode_change() -> Result<()> {
    cell("mode_change.yaml").await
}

#[tokio::test(flavor = "multi_thread")]
async fn minimax_code_matrix_thinking() -> Result<()> {
    cell("thinking.yaml").await
}
