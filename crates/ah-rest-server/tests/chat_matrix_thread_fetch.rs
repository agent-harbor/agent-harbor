// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-network chat matrix — BoundedThread fetch parity test.
//!
//! Verifies five deferred spec entries:
//!
//! - `chat_matrix_thread_fetch_github` from `GitHub-Channel.milestones.org`
//! - `chat_matrix_thread_fetch_gitlab` from `GitLab-Channel.milestones.org`
//! - `chat_matrix_thread_fetch_linear` from `Linear-Channel.milestones.org`
//! - `chat_matrix_thread_fetch_email`  from `Email-Channel.milestones.org` (M3)
//! - `chat_matrix_thread_fetch_zulip`  from `Zulip-Channel.milestones.org` (M3)
//!
//! All BoundedThread adapters expose the same `fetch_thread`
//! contract: a 10-comment thread seeded on the mock (or, in email's
//! and zulip's case, on the in-memory synthetic thread store) comes
//! back as a `BoundedThread` whose `comments` vector has 10 entries.
//!
//! Email's `fetch_thread` is reconstructive: the adapter walks
//! Message-ID / In-Reply-To / References to build the thread.
//! Zulip's `fetch_thread` is topic-scoped: the topic IS the
//! BoundedThread, so the adapter walks the topic's messages via
//! `get_messages` with a `stream:<id> topic:<name>` narrow.  The
//! matrix scenario abstracts over the reconstruction by seeding the
//! adapter's in-memory thread store directly — the contract being
//! tested is that ten seeded messages come back as a count of ten.

#[allow(dead_code)]
mod chat_matrix;
#[allow(dead_code)]
mod irc_fixtures;
#[allow(dead_code)]
mod matrix_fixtures;

use crate::chat_matrix::adapters::email::EmailMatrixAdapter;
use crate::chat_matrix::adapters::github::GitHubMatrixAdapter;
use crate::chat_matrix::adapters::gitlab::GitLabMatrixAdapter;
use crate::chat_matrix::adapters::linear::LinearMatrixAdapter;
use crate::chat_matrix::adapters::zulip::ZulipMatrixAdapter;
use crate::chat_matrix::scenarios::run_thread_fetch_scenario_for;

/// `chat_matrix_thread_fetch_github`,
/// `chat_matrix_thread_fetch_gitlab`,
/// `chat_matrix_thread_fetch_linear`,
/// `chat_matrix_thread_fetch_email`, and
/// `chat_matrix_thread_fetch_zulip` — the BoundedThread fetch contract
/// is uniform across all five adapters.
#[tokio::test(flavor = "multi_thread")]
async fn chat_matrix_thread_fetch() {
    let _ = tracing_subscriber::fmt::try_init();

    let github = GitHubMatrixAdapter::new();
    run_thread_fetch_scenario_for(&github).await;

    let gitlab = GitLabMatrixAdapter::new();
    run_thread_fetch_scenario_for(&gitlab).await;

    let linear = LinearMatrixAdapter::new();
    run_thread_fetch_scenario_for(&linear).await;

    let email = EmailMatrixAdapter::new();
    run_thread_fetch_scenario_for(&email).await;

    let zulip = ZulipMatrixAdapter::new();
    run_thread_fetch_scenario_for(&zulip).await;
}
