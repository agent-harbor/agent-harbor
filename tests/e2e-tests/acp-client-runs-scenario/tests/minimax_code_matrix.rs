// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! MiniMax Code's cells of the ACP matrices (MiniMax Code campaign M11).
//!
//! `matrix_simple.rs` and `matrix_tools.rs` list `AgentType::MinimaxCode` in
//! their agent vectors, so a full matrix run includes it. These tests run the
//! same cells, one scenario each through the shared
//! [`run_agent_scenario_test`], for MiniMax Code alone, so they can be run
//! while iterating without every other agent's binary. A host without `mcode`
//! records a tracked skip.

use acp_client_runs_scenario::agent_launcher::AgentLauncher;
use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::test_template::run_agent_scenario_test;
use anyhow::Result;
use std::path::PathBuf;

fn scenario(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../scenarios/e2e")
        .join(name)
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
