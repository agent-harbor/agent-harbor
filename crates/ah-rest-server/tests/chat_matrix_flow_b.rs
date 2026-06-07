// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-network chat matrix — Flow B (in-room workspace picker) test.
//!
//! Verifies the deferred spec entry
//! `chat_matrix_flow_b_includes_slack` from
//! `specs/Public/Slack-Chat.milestones.org`.  The same scenario is run
//! against Telegram and Slack, proving the Flow B contract is
//! network-agnostic — a bare `/connect` opens a workspace picker
//! carrying every workspace the user can reach, and selecting one
//! creates a `chat_room_bindings` row.

#[allow(dead_code)]
mod chat_matrix;

#[allow(dead_code)]
mod irc_fixtures;

#[allow(dead_code)]
mod matrix_fixtures;

use crate::chat_matrix::adapters::irc::IrcMatrixAdapter;
use crate::chat_matrix::adapters::matrix::MatrixMatrixAdapter;
use crate::chat_matrix::adapters::slack::SlackMatrixAdapter;
use crate::chat_matrix::adapters::telegram::TelegramMatrixAdapter;
use crate::chat_matrix::scenarios::run_flow_b_scenario_for;

/// `chat_matrix_flow_b_includes_slack` — the Flow B round-trip runs
/// identically on Telegram, Slack, and IRC.  Telegram and IRC drive
/// the full picker-text round-trip (bare `/connect` → picker → text
/// reply → binding lands).  Slack's matrix-test scope asserts only the
/// picker content (the block-action click path is covered by the
/// per-network `slack_room_flow_b_workspace_picker` test in
/// `slack_m3.rs`).
///
/// Future networks (Discord, Teams, Zulip) extend this list by
/// adding their own `*MatrixAdapter` and a call to
/// `run_flow_b_scenario_for(&NewAdapter::new()).await` below.
#[tokio::test(flavor = "multi_thread")]
async fn chat_matrix_flow_b() {
    let _ = tracing_subscriber::fmt::try_init();

    let telegram = TelegramMatrixAdapter::new();
    run_flow_b_scenario_for(&telegram).await;

    let slack = SlackMatrixAdapter::new();
    run_flow_b_scenario_for(&slack).await;

    // IRC-Channel M3: the Flow B scenario now includes IRC.  The
    // adapter brings up its own ergo subprocess in
    // `setup_install_for_flow_b`, drives the bare `/connect` from
    // alice + the picker selection PM, and asserts the
    // `chat_room_bindings` row lands for `ws-matrix-b`.
    let irc = IrcMatrixAdapter::new();
    run_flow_b_scenario_for(&irc).await;

    // Matrix-Channel M3: the Flow B scenario now includes Matrix.
    // The adapter brings up its own dendrite subprocess in
    // `setup_install_for_flow_b`, drives the bare `@bot /connect`
    // from alice + the picker selection DM, and asserts the
    // `chat_room_bindings` row lands for `ws-matrix-b`.  Matrix is
    // the 10th and final conversational-channel adapter — landing it
    // in the cross-network parity matrix completes the initiative.
    let matrix = MatrixMatrixAdapter::new();
    run_flow_b_scenario_for(&matrix).await;
}
