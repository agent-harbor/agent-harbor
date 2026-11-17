// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Cursor native-id resume arm
//! (`acp_client_runs_scenario::cursor_native_id`), run once against the dev
//! shell's real `cursor-agent`.
//!
//! Mock justification: the only mock is the LLM endpoint,
//! `llm-api-proxy test-server --agent-type cursor`, the repository's mocked
//! Cursor service. A test cannot reach Cursor's real service (it needs a paid
//! account and is not deterministic). The mock serves Cursor's own protocol,
//! including the conversation state (KV blobs and conversation checkpoints) a
//! resume depends on; `cursor-agent`, its chat store and its resume path are
//! real.

use std::time::Duration;

use acp_client_runs_scenario::cursor_native_id::cursor_native_id_resume;

/// The recorded id is resumed and the first resumed request carries the
/// recorded session's turn, not the decoy's.
#[tokio::test(flavor = "multi_thread")]
async fn cursor_native_id_resume_carries_the_recorded_turn() -> anyhow::Result<()> {
    let executable = which::which("cursor-agent").map_err(|error| {
        anyhow::anyhow!("cursor-agent must be on PATH (provided by the Nix dev shell): {error}")
    })?;
    let mut report = String::new();
    let outcome = cursor_native_id_resume(&executable, &mut report, Duration::from_secs(400)).await;
    // The arm's report goes to this test's own log file, named on failure.
    let log_path =
        std::env::temp_dir().join(format!("cursor-native-id-arm-{}.log", uuid::Uuid::new_v4()));
    std::fs::write(&log_path, &report)?;
    let resumed =
        outcome.map_err(|error| anyhow::anyhow!("{error:#}; log: {}", log_path.display()))?;
    assert_eq!(
        resumed.argv.iter().filter(|word| word.contains(&resumed.native_id)).count(),
        1
    );
    Ok(())
}
