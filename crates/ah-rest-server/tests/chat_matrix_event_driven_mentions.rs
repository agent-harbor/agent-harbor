// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-network chat matrix — EventDriven mention model test.
//!
//! Verifies the deferred spec entry `chat_matrix_event_driven_mentions`
//! from `specs/Public/Linear-Channel.milestones.org`.  The
//! `EventDriven` mention-resolution contract: for adapters that
//! declare it (Linear today; MS Teams when its adapter lands), the
//! webhook arrival itself is the address signal — the dispatcher
//! invokes the agent even when the body carries no `@bot` string.
//!
//! This is the documented contrast with Slack's
//! `FullReadActOnMention` model (covered by
//! `chat_matrix_attention_model.rs`), where the classifier would
//! return `Attention::Buffer` for an unaddressed body.  The matrix
//! file is structured to accept Teams as a column when it lands.

#[allow(dead_code)]
mod chat_matrix;
#[allow(dead_code)]
mod irc_fixtures;
#[allow(dead_code)]
mod matrix_fixtures;

use crate::chat_matrix::adapters::linear::LinearMatrixAdapter;
use crate::chat_matrix::scenarios::{
    fresh_state, run_event_driven_scenario_for_linear, start_server,
};
use crate::chat_matrix::ChatMatrixAdapter;

/// `chat_matrix_event_driven_mentions` — for EventDriven adapters, the
/// dispatcher invokes the agent without a body-string scan.
#[tokio::test(flavor = "multi_thread")]
async fn chat_matrix_event_driven_mentions() {
    let _ = tracing_subscriber::fmt::try_init();

    let adapter = LinearMatrixAdapter::new();
    assert!(
        adapter.supports_event_driven_mentions(),
        "Linear adapter must declare EventDriven mention support"
    );

    let mut state = fresh_state().await;
    let ctx = adapter
        .setup_install_with_binding(&mut state, "ws-matrix-event-driven")
        .await;
    let scripted = adapter
        .last_scripted_dispatcher()
        .expect("Linear adapter stashed its scripted dispatcher on setup");

    let (addr, serve) = start_server(state).await;

    run_event_driven_scenario_for_linear(&adapter, scripted, &ctx, addr).await;

    serve.abort();
}
