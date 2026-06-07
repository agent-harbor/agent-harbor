// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-network chat matrix — attention-model (Buffer-vs-Invoke)
//! parity test.
//!
//! Verifies the deferred spec entry
//! `chat_matrix_attention_model_includes_slack` from
//! `specs/Public/Slack-Chat.milestones.org`.  The scenario is run
//! against Telegram and Slack: three ambient messages buffer to
//! `channel_messages` without firing an agent invocation, then one
//! addressed message buffers AND triggers the dispatcher's invoke
//! path.  Assertions are network-agnostic — only the @mention syntax
//! differs per network.

#[allow(dead_code)]
mod chat_matrix;
#[allow(dead_code)]
mod irc_fixtures;
#[allow(dead_code)]
mod matrix_fixtures;

use crate::chat_matrix::adapters::slack::SlackMatrixAdapter;
use crate::chat_matrix::adapters::telegram::TelegramMatrixAdapter;
use crate::chat_matrix::scenarios::run_attention_scenario_for;

/// `chat_matrix_attention_model_includes_slack` — the FullRead-
/// ActOnMention classifier behaves identically on Telegram and Slack.
#[tokio::test(flavor = "multi_thread")]
async fn chat_matrix_attention_model() {
    let _ = tracing_subscriber::fmt::try_init();

    let telegram = TelegramMatrixAdapter::new();
    run_attention_scenario_for(&telegram).await;

    let slack = SlackMatrixAdapter::new();
    run_attention_scenario_for(&slack).await;
}
