// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-network chat matrix — BoundedThread fetch parity test.
//!
//! Verifies three deferred spec entries:
//!
//! - `chat_matrix_thread_fetch_github` from `GitHub-Channel.milestones.org`
//! - `chat_matrix_thread_fetch_gitlab` from `GitLab-Channel.milestones.org`
//! - `chat_matrix_thread_fetch_linear` from `Linear-Channel.milestones.org`
//!
//! All three BoundedThread adapters expose the same `fetch_thread`
//! contract: a 10-comment thread seeded on the mock comes back as a
//! `BoundedThread` whose `comments` vector has 10 entries.

#[allow(dead_code)]
mod chat_matrix;

use crate::chat_matrix::adapters::github::GitHubMatrixAdapter;
use crate::chat_matrix::adapters::gitlab::GitLabMatrixAdapter;
use crate::chat_matrix::adapters::linear::LinearMatrixAdapter;
use crate::chat_matrix::scenarios::run_thread_fetch_scenario_for;

/// `chat_matrix_thread_fetch_github`,
/// `chat_matrix_thread_fetch_gitlab`, and
/// `chat_matrix_thread_fetch_linear` — the BoundedThread fetch contract
/// is uniform across all three adapters.
#[tokio::test(flavor = "multi_thread")]
async fn chat_matrix_thread_fetch() {
    let _ = tracing_subscriber::fmt::try_init();

    let github = GitHubMatrixAdapter::new();
    run_thread_fetch_scenario_for(&github).await;

    let gitlab = GitLabMatrixAdapter::new();
    run_thread_fetch_scenario_for(&gitlab).await;

    let linear = LinearMatrixAdapter::new();
    run_thread_fetch_scenario_for(&linear).await;
}
