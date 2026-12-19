// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The stand-in agent and the recording front are shell scripts, like the
// rest of the transparent-capture launch harnesses.
#![cfg(unix)]
#![allow(clippy::disallowed_methods)]

//! A local launch never starts again on an account whose organization
//! refuses Claude Code's subscription login, and every launch names the
//! account it chose (`specs/Credentials-Management.md` § Accounts their
//! organization refuses, and § Accounts known to be at a limit, rule 5).
//!
//! [`a_launch_never_starts_again_on_an_account_its_organization_refused`]
//! launches as the dotfiles `ai --ah-lite -p … claude` wrapper does, without
//! `--account`, on a host with two stored Claude accounts. The most recently
//! used one is chosen, and the provider answers its login with the
//! organization refusal (a `403` saying OAuth authentication is not allowed
//! for this organization), which the stand-in agent shows as Claude Code
//! does. The capture proxy must record the refusal in the device's store, and
//! the next launch must start on the other account and name the refused one
//! as not usable.
//!
//! [`a_launch_pinned_to_an_account_its_organization_refused_stops_and_says_why`]
//! pins the refused account with `--account` once its refusal is recorded:
//! a pin never fails over, so the launch must not start the agent, and must
//! name the refusal and `ah credentials verify`.
//!
//! [`a_launch_that_records_no_limits_still_records_the_refusal`] repeats the
//! first on a host whose daemon database does not exist before the launch,
//! so the capture wrapper records no limits: the refusal must be recorded
//! all the same.
//!
//! The first launch of each test is one-shot (`-p`), so the refusal it
//! meets moves it to the other account within the launch (rule 6), as a
//! limit met at start does.
//!
//! [`a_routine_launch_names_the_account_it_starts_on`] launches on a host
//! with one stored account: a routine choice, which must still print the
//! one line naming the account, so a pane says which account it runs on.
//!
//! What is real and what is not: `common/host_home_launch.rs`. The provider
//! is a loopback HTTP fixture answering the refusal's status and body as
//! Anthropic sends them; nothing of Agent Harbor's own is mocked.
//!
//! @spec specs/Credentials-Management.md

use std::collections::BTreeMap;

use ah_cred_test_server::inference::InferenceReply;
use serde_json::{Value, json};

#[path = "common/host_home_launch.rs"]
mod host_home_launch;

use host_home_launch::{FixtureAccount, Host, ORGANIZATION_REFUSAL_SHOWN};

/// The account selection chooses first (the most recently used); its
/// organization refuses its subscription login.
const REFUSED_ACCOUNT: &str = "org-refused-fixture";
const REFUSED_TOKEN: &str = "invented-oauth-access-org-refused";

/// The other account; its provider answers.
const FREE_ACCOUNT: &str = "org-free-fixture";
const FREE_TOKEN: &str = "invented-oauth-access-org-free";

/// The device store's record of local launches' refusals.
const LAUNCH_HEALTH_FILE: &str = "launch-account-health.json";

/// Anthropic's organization refusal as a `403`, in its error envelope
/// (`specs/Remote-LLM-Proxy-Account-Selection.md` § The organization refusal).
fn organization_refusal() -> InferenceReply {
    InferenceReply::error(
        403,
        json!({
            "type": "error",
            "error": {
                "type": "permission_error",
                "message": "OAuth authentication is currently not allowed for this organization."
            }
        }),
    )
}

fn free_account() -> FixtureAccount {
    FixtureAccount {
        name: FREE_ACCOUNT,
        token: FREE_TOKEN,
        used_ago: chrono::Duration::hours(3),
        reply: InferenceReply::ok(Vec::new()),
    }
}

/// The records of the device's launch health file, by account id; empty
/// when there is none.
fn launch_health_records(host: &Host) -> BTreeMap<String, Value> {
    let path = host.credentials_dir().join(LAUNCH_HEALTH_FILE);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return BTreeMap::new();
    };
    let file: Value = serde_json::from_str(&text).expect("the launch health file parses");
    file["accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|record| Some((record["account_id"].as_str()?.to_string(), record.clone())))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_never_starts_again_on_an_account_its_organization_refused() {
    let mut host = Host::new(vec![
        FixtureAccount {
            name: REFUSED_ACCOUNT,
            token: REFUSED_TOKEN,
            used_ago: chrono::Duration::minutes(1),
            reply: organization_refusal(),
        },
        free_account(),
    ])
    .await;

    // The first launch starts on the most recently used account, as nothing
    // is known against it yet, and says so; the agent meets the refusal, and
    // the one-shot launch is made again on the other account (rule 6).
    let first = host.launch(None).await;
    assert_eq!(
        first.statuses(),
        vec![json!(403), json!(200)],
        "the first launch met the refusal, then started again on the other account: {}",
        host.diagnostics(&first)
    );
    assert!(first.status.success(), "{}", host.diagnostics(&first));
    assert!(
        first.shown.contains(&format!(
            "account '{REFUSED_ACCOUNT}': its organization refuses the agent's subscription \
             login; starting again on the next account"
        )),
        "the launch said why it started again: {}",
        host.diagnostics(&first)
    );
    assert!(
        first.shown.contains(ORGANIZATION_REFUSAL_SHOWN),
        "the agent showed the refusal: {}",
        host.diagnostics(&first)
    );
    assert!(
        first.shown.contains(&format!("starting on '{REFUSED_ACCOUNT}'")),
        "the launch named the account it chose: {}",
        host.diagnostics(&first)
    );

    // The capture proxy recorded the refusal on the account, in the device's
    // store, and never a credential.
    let records = launch_health_records(&host);
    let record = records
        .iter()
        .find(|(id, _)| id.ends_with(&format!(":{REFUSED_ACCOUNT}")))
        .map(|(_, record)| record)
        .unwrap_or_else(|| {
            panic!(
                "the refusal was recorded on the account: {records:?}; {}",
                host.diagnostics(&first)
            )
        });
    assert_eq!(record["state"], "unhealthy", "{record}");
    assert_eq!(record["cause"], "organization_refused", "{record}");
    assert_eq!(record["failure_class"], "oauth_org_not_allowed", "{record}");
    assert!(
        records.keys().all(|id| !id.ends_with(&format!(":{FREE_ACCOUNT}"))),
        "the other account has no record: {records:?}"
    );
    let file = std::fs::read_to_string(host.credentials_dir().join(LAUNCH_HEALTH_FILE))
        .expect("the launch health file");
    assert!(
        !file.contains(REFUSED_TOKEN) && !file.contains("not allowed for this organization"),
        "the health file holds no credential and no provider message"
    );

    // The next launch, still without --account, skips the refused account
    // though it is the most recently used, says why, and is answered.
    let second = host.launch(None).await;
    assert!(second.status.success(), "{}", host.diagnostics(&second));
    assert_eq!(
        second.statuses(),
        vec![json!(200)],
        "the second launch started on the other account: {}",
        host.diagnostics(&second)
    );
    assert_eq!(
        host.provider.state.inference_calls(),
        BTreeMap::from([
            (FREE_ACCOUNT.to_string(), 2),
            (REFUSED_ACCOUNT.to_string(), 1),
        ]),
        "the refused account was tried once in all: {}",
        host.diagnostics(&second)
    );
    assert!(
        second.shown.contains(&format!("starting on '{FREE_ACCOUNT}'")),
        "the launch named the account it chose: {}",
        host.diagnostics(&second)
    );
    assert!(
        second.shown.contains(&format!(
            "{REFUSED_ACCOUNT}: not usable here: its organization refuses"
        )),
        "the notice named the refused account and why: {}",
        host.diagnostics(&second)
    );
}

/// Rule 1 on a launch whose capture wrapper records no limits (no daemon
/// database before the launch): the refusal is recorded all the same, and
/// the next launch starts on the other account.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_that_records_no_limits_still_records_the_refusal() {
    let mut host = Host::new_without_daemon_database(vec![
        FixtureAccount {
            name: REFUSED_ACCOUNT,
            token: REFUSED_TOKEN,
            used_ago: chrono::Duration::minutes(1),
            reply: organization_refusal(),
        },
        free_account(),
    ])
    .await;
    let first = host.launch(None).await;
    assert_eq!(
        first.statuses(),
        vec![json!(403), json!(200)],
        "{}",
        host.diagnostics(&first)
    );
    let records = launch_health_records(&host);
    assert!(
        records.keys().any(|id| id.ends_with(&format!(":{REFUSED_ACCOUNT}"))),
        "the refusal was recorded without a limit recording: {records:?}; {}",
        host.diagnostics(&first)
    );
    let second = host.launch(None).await;
    assert_eq!(
        second.statuses(),
        vec![json!(200)],
        "{}",
        host.diagnostics(&second)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_pinned_to_an_account_its_organization_refused_stops_and_says_why() {
    let mut host = Host::new(vec![
        FixtureAccount {
            name: REFUSED_ACCOUNT,
            token: REFUSED_TOKEN,
            used_ago: chrono::Duration::minutes(1),
            reply: organization_refusal(),
        },
        free_account(),
    ])
    .await;
    // The refusal is met and recorded, as in the test above.
    let first = host.launch(None).await;
    assert_eq!(
        first.statuses(),
        vec![json!(403), json!(200)],
        "{}",
        host.diagnostics(&first)
    );

    // A launch pinned to that account (`--account`, as `ai --ah-account`
    // passes it) is the person's choice, so it does not fail over to another
    // account: it does not start the agent, and says why and how to clear it.
    let pinned = host.launch(Some(REFUSED_ACCOUNT)).await;
    assert!(!pinned.status.success(), "{}", host.diagnostics(&pinned));
    assert!(
        pinned.runs.is_empty(),
        "the agent did not start: {}",
        host.diagnostics(&pinned)
    );
    assert!(
        pinned.shown.contains("its organization refuses the agent's subscription login")
            && pinned.shown.contains("ah credentials verify"),
        "the launch named the refusal and how to clear it: {}",
        host.diagnostics(&pinned)
    );
    assert_eq!(
        host.provider.state.inference_calls(),
        BTreeMap::from([
            (FREE_ACCOUNT.to_string(), 1),
            (REFUSED_ACCOUNT.to_string(), 1),
        ]),
        "the pinned launch sent nothing: {}",
        host.diagnostics(&pinned)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_routine_launch_names_the_account_it_starts_on() {
    let mut host = Host::new(vec![free_account()]).await;
    let launch = host.launch(None).await;
    assert!(launch.status.success(), "{}", host.diagnostics(&launch));
    assert!(
        launch.shown.contains(&format!(
            "ah: claude accounts: starting on '{FREE_ACCOUNT}'"
        )),
        "a routine launch still names its account: {}",
        host.diagnostics(&launch)
    );
}
