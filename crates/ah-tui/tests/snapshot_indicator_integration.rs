// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Snapshot indicator placement integration tests.
//!
//! These tests spawn the real session recorder (`ah agent record`) with overlay
//! mode, drive a real third-party agent via the mock LLM server, and verify
//! that snapshot indicators (▶) appear at the correct terminal lines.
//!
//! The test monitors the "Snapshots: N" counter in the status bar to detect
//! when new snapshots are recorded, then captures golden screenshots of the
//! full TUI for visual regression testing.
//!
//! # Prerequisites
//!
//! - `ah` binary built (production session recorder)
//! - `llm-api-proxy` binary built (mock LLM server)
//! - Scenario files for each agent in `tests/scenarios/session/`
//! - `claude` / `codex` / `opencode` / `goose` binaries available
//!
//! # Test Architecture
//!
//! 1. Start llm-api-proxy in scenario mode
//! 2. Start `ah agent record` in overlay mode wrapping the real agent
//! 3. Monitor the status bar for snapshot counter increments
//! 4. At each increment, capture screen and compare with golden snapshot
//! 5. Verify ▶ indicators are at agent-specific visual boundaries

#[ignore = "Requires real agent binaries and screen parsing implementation"]
#[tokio::test]
async fn snapshot_indicator_claude_code() {
    // TODO: Implement once agent-specific screen parsing is ready
}

#[ignore = "Requires real agent binaries and screen parsing implementation"]
#[tokio::test]
async fn snapshot_indicator_codex() {
    // TODO: Implement once agent-specific screen parsing is ready
}
