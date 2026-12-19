// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The stand-in agent and the recording front are shell scripts, like the
// rest of the transparent-capture launch harnesses.
#![cfg(unix)]
#![allow(clippy::disallowed_methods)]

//! Fleet bug FC10, requirement 2: a usage limit met at start moves a local
//! launch to the next account (`specs/Credentials-Management.md`
//! § Multi-Account Selection Policy, "A limit met at start").
//!
//! [`a_weekly_limit_met_at_start_moves_a_host_home_launch_to_the_next_account`]
//! runs the launch the dotfiles `ai --ah-lite -p … claude` wrapper makes
//! (`ah claude --no-sandbox --working-copy in-place --fs-snapshots disable
//! --home-isolation host -- -p …`, without `--account`) on a host with two
//! stored Claude accounts and no limit data. Selection chooses the most
//! recently used one, whose provider answers the first request with a `429`
//! carrying Claude's unified limit headers for a spent weekly window; the
//! stand-in agent then does what Claude Code does (prints the limit and
//! exits 1). The launch must be made again on the other account, whose
//! provider answers, and end successfully, with a line on stderr saying why.
//!
//! What is real and what is not: `common/host_home_launch.rs`.
//!
//! @spec specs/Credentials-Management.md

use std::collections::BTreeMap;

use ah_cred_test_server::inference::{InferenceReply, UnifiedWindow, unified_headers};
use serde_json::json;

#[path = "common/host_home_launch.rs"]
mod host_home_launch;

use host_home_launch::{FixtureAccount, Host};

/// The account selection chooses first (the most recently used); its
/// provider refuses with a spent weekly window.
const SPENT_ACCOUNT: &str = "fc10-spent-fixture";
const SPENT_TOKEN: &str = "invented-oauth-access-fc10-spent";

/// The other account; its provider answers.
const FREE_ACCOUNT: &str = "fc10-free-fixture";
const FREE_TOKEN: &str = "invented-oauth-access-fc10-free";

/// The two fixture accounts, [`SPENT_ACCOUNT`] the most recently used: its
/// token is refused with a spent weekly window (Claude's unified headers:
/// `7d` `rejected` at 100 %, the reset 2 days 22 hours ahead), and
/// [`FREE_TOKEN`] is answered.
fn fixture_accounts() -> Vec<FixtureAccount> {
    let now = chrono::Utc::now().timestamp();
    vec![
        FixtureAccount {
            name: SPENT_ACCOUNT,
            token: SPENT_TOKEN,
            used_ago: chrono::Duration::minutes(1),
            reply: InferenceReply::rate_limited(unified_headers(&[
                UnifiedWindow {
                    label: "5h",
                    utilization: 0.0,
                    reset_unix_secs: now + 3_600,
                    status: "allowed",
                },
                UnifiedWindow {
                    label: "7d",
                    utilization: 1.0,
                    reset_unix_secs: now + 2 * 86_400 + 22 * 3_600,
                    status: "rejected",
                },
            ])),
        },
        FixtureAccount {
            name: FREE_ACCOUNT,
            token: FREE_TOKEN,
            used_ago: chrono::Duration::hours(3),
            reply: InferenceReply::ok(unified_headers(&[
                UnifiedWindow {
                    label: "5h",
                    utilization: 0.05,
                    reset_unix_secs: now + 3_600,
                    status: "allowed",
                },
                UnifiedWindow {
                    label: "7d",
                    utilization: 0.2,
                    reset_unix_secs: now + 5 * 86_400,
                    status: "allowed",
                },
            ])),
        },
    ]
}

/// The launch above with no stdin, on a host whose most recently used Claude
/// account is at its weekly limit (nobody knows it yet): the agent meets the
/// limit on its first request and exits 1, the launch is made again,
/// selection now skips the spent account, and the other account answers.
/// The launch succeeds; the provider saw one request from each account, the
/// spent one first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_weekly_limit_met_at_start_moves_a_host_home_launch_to_the_next_account() {
    let mut host = Host::new(fixture_accounts()).await;
    let launch = host.launch(None).await;
    let diagnostics = || host.diagnostics(&launch);

    assert!(launch.status.success(), "{}", diagnostics());
    assert_eq!(
        launch.statuses(),
        vec![json!(429), json!(200)],
        "the agent met the limit on the chosen account, then was answered on the next: {}",
        diagnostics()
    );
    assert!(
        launch.runs.iter().all(|run| run["credential_source"].is_string()),
        "each run had a projected credential: {}",
        diagnostics()
    );
    assert_eq!(
        host.provider.state.inference_calls(),
        BTreeMap::from([
            (FREE_ACCOUNT.to_string(), 1),
            (SPENT_ACCOUNT.to_string(), 1),
        ]),
        "{}",
        diagnostics()
    );
    // The refused attempt's message, the launcher's notice, then the answer.
    let shown = &launch.shown;
    let position = |needle: &str| {
        shown
            .find(needle)
            .unwrap_or_else(|| panic!("{needle:?} was not shown: {}", diagnostics()))
    };
    let refused = position("You've hit your weekly limit");
    let notice = position(&format!(
        "account '{SPENT_ACCOUNT}' is at its weekly usage limit"
    ));
    assert!(
        refused < notice && shown[notice..].lines().any(|line| line.trim() == "OK"),
        "the refusal, the notice, then the answer: {}",
        diagnostics()
    );
    assert!(shown.contains("starting again on the next account"));
}
