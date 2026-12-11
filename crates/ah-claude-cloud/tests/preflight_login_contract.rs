// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The CLD-M3 preflight's contract around its checks: the canary's task, the
//! repositories `repo-access` accepts, the account login it reads, the
//! claim gate built on its records, and the provision outcome a launch
//! follows (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Accounts and
//! their logins", § "`ah cloud preflight` (CLD-AREQ5)", § "The canary
//! (CLD-AREQ5)", § "Provisioning and the container limit", and § "Design:
//! banked resets" for the claim's condition, CLD-AREQ17).
//!
//! # Mocks
//!
//! * **The cloud-session API** is the fixture server of `tests/common` (a
//!   real HTTP server on 127.0.0.1) answering the hand-made repository-access
//!   fixture (`fixtures/README.md`); it records every request, so a test can
//!   assert what was sent and that nothing else was.
//! * **The account's login** is a real config dir in a temp dir, read with
//!   [`read_login`] (the operator-filled dir `ConfigDirLogins` reads); the
//!   access token is the invented `common::TOKEN`.
//! * **Preflight records** are built in the test, in the shape
//!   `run_preflight` stores them (every check named, the checks after a
//!   failure `skipped`), since the claim gate reads only stored records.
//! * **Session events** are built in the test in the `env_manager_log` shape
//!   captured live on 2026-12-10 (the module docs of `provision`), and in the
//!   shape of an assistant message quoting it.

mod common;

use ah_claude_cloud::api::Event;
use ah_claude_cloud::login::{REQUIRED_SCOPES, read_login};
use ah_claude_cloud::preflight::{
    CHECKS, CLAIM_LAUNCHABLE_MAX_AGE_MS, LOGIN, can_start_sessions, canary_branch, canary_prompt,
    check_repo_access, evaluate_login,
};
use ah_claude_cloud::provision::{ProvisionOutcome, provision_outcome};
use ah_claude_cloud::{CloudClient, TokenSource};
use ah_domain_types::cloud_account::{CloudCheckStatus, CloudPreflightCheck, CloudPreflightRecord};
use common::{FAR_FUTURE_MS, FixtureServer, Route, fixture};
use serde_json::json;

const ORG: &str = "org-11111111-2222";
const NOW: i64 = 1_800_000_000_000;
const HOUR: i64 = 3_600_000;

// ---------------------------------------------------------------------------
// The canary and repo-access

/// The canary session's task (spec § "The canary (CLD-AREQ5)"): push
/// `claude/canary-<account>` at the remote default branch's tip, and do not
/// delete it, because cloud sessions cannot (their GitHub proxy refuses
/// branch deletions) and the launch host deletes it. Each account's prompt
/// names its own branch.
#[test]
fn the_canary_prompt_asks_for_the_push_and_leaves_the_delete_to_the_host() {
    let branch = canary_branch("acct-a");
    assert_eq!(branch, "claude/canary-acct-a");
    let prompt = canary_prompt("acct-a");
    assert!(prompt.contains("git push origin"), "{prompt}");
    assert!(prompt.contains("default branch"), "{prompt}");
    assert!(
        prompt.contains(&format!(":refs/heads/{branch}")),
        "{prompt}"
    );
    assert!(prompt.contains("Do not delete the branch"), "{prompt}");
    assert!(
        !canary_prompt("acct-b").contains(&branch),
        "another account's canary pushes its own branch"
    );
}

/// `repo-access` checks every repository of the batch, as
/// `github.com/<owner>/<name>`, in order, the first failure ending it (spec
/// § `ah cloud preflight`). An identity that is not one, a deeper path, an
/// empty owner or another host, fails the check naming the repository as
/// not a github.com repository, and no request is sent for it.
#[tokio::test]
async fn repo_access_refuses_a_repository_that_is_not_github_owner_name() {
    let server = FixtureServer::start(vec![Route::get(
        &format!("/api/oauth/organizations/{ORG}/code/repos/example-org/demo-repo"),
        200,
        fixture("repo_access_installed.json"),
    )])
    .await;
    let (_config, credentials) = common::config_dir_with_credentials(FAR_FUTURE_MS);
    let client = CloudClient::new(
        server.base.clone(),
        &TokenSource::CredentialsFile(credentials),
    )
    .expect("a client over the fixture server");
    let good = "github.com/example-org/demo-repo".to_owned();

    let passed = check_repo_access(&client, ORG, std::slice::from_ref(&good), false)
        .await
        .expect("an installed app passes");
    assert_eq!(passed, "github.com/example-org/demo-repo: app installed");

    for repo in [
        "github.com/example-org/demo-repo/tree",
        "github.com//demo-repo",
        "gitlab.com/example-org/demo-repo",
    ] {
        let failed = check_repo_access(&client, ORG, &[good.clone(), repo.to_owned()], false)
            .await
            .expect_err("the check fails");
        assert_eq!(failed, format!("{repo}: not a github.com repository"));
    }
    let requests = server.requests();
    assert_eq!(
        requests.len(),
        4,
        "one request per check, for the good repository"
    );
    assert!(
        requests.iter().all(|r| r.path.ends_with("/code/repos/example-org/demo-repo")),
        "{requests:?}"
    );
}

// ---------------------------------------------------------------------------
// The login

/// `claudeAiOauth.expiresAt` is the access token's expiry in epoch
/// milliseconds (§ "Accounts and their logins"). Written as a numeric string
/// it is read all the same (as the API client's token reader reads it), so
/// an expired login fails the preflight's `login` check as expired instead
/// of passing it.
#[test]
fn an_expiry_written_as_a_string_is_read_and_enforced() {
    let tmp = tempfile::tempdir().unwrap();
    let expires: i64 = 1_795_000_000_000;
    std::fs::write(
        tmp.path().join(".credentials.json"),
        json!({"claudeAiOauth": {
            "accessToken": common::TOKEN,
            "expiresAt": expires.to_string(),
            "scopes": REQUIRED_SCOPES,
        }})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        tmp.path().join(".claude.json"),
        json!({"oauthAccount": {"organizationUuid": ORG}}).to_string(),
    )
    .unwrap();

    let login = read_login("acct-a", tmp.path()).expect("the login is read");
    assert_eq!(login.expires_at_ms, Some(expires));
    assert!(!login.is_expired(expires - 1));
    assert!(login.is_expired(expires));
    assert!(evaluate_login(Ok(&login), Some(&Ok(())), expires - 60_000).is_ok());
    let detail = evaluate_login(Ok(&login), Some(&Ok(())), expires + 60_000)
        .expect_err("an expired login fails the login check");
    assert!(detail.contains("expired"), "{detail}");
}

// ---------------------------------------------------------------------------
// The claim gate

/// A preflight record as `run_preflight` stores it: every check of
/// [`CHECKS`] named, in order, with `statuses`.
fn preflight_record(checked_at_ms: i64, statuses: [CloudCheckStatus; 5]) -> CloudPreflightRecord {
    let checks: Vec<CloudPreflightCheck> = CHECKS
        .into_iter()
        .zip(statuses)
        .map(|(name, status)| CloudPreflightCheck {
            name: name.to_owned(),
            status,
            detail: String::new(),
        })
        .collect();
    let failed_check = checks
        .iter()
        .find(|check| check.status == CloudCheckStatus::Failed)
        .map(|check| check.name.clone())
        .unwrap_or_default();
    CloudPreflightRecord {
        account: "acct-a".into(),
        host: "host-1".into(),
        checked_at_ms,
        passed: failed_check.is_empty(),
        failed_check,
        checks,
        ..CloudPreflightRecord::default()
    }
}

/// A claim's "sessions can be started" (CLD-AREQ17; spec § Design: banked
/// resets, the gate's condition 2) rests on the account's newest preflight
/// that ran its checks. A preflight that failed at `login`, every later
/// check skipped, is that preflight: the claim is refused as
/// `preflight_failed` naming `login`, never vouched for by an older pass and
/// never taken for no preflight at all.
#[test]
fn a_newest_preflight_failed_at_login_refuses_the_claim() {
    use CloudCheckStatus::{Failed, Passed, Skipped};
    let full_pass = preflight_record(NOW - 2 * HOUR, [Passed; 5]);
    let login_failed = preflight_record(NOW - HOUR, [Failed, Skipped, Skipped, Skipped, Skipped]);
    assert_eq!(
        can_start_sessions(
            std::slice::from_ref(&full_pass),
            NOW,
            CLAIM_LAUNCHABLE_MAX_AGE_MS
        ),
        Ok(()),
        "the full pass alone vouches"
    );
    let alone = can_start_sessions(
        std::slice::from_ref(&login_failed),
        NOW,
        CLAIM_LAUNCHABLE_MAX_AGE_MS,
    )
    .expect_err("a preflight that failed at login is a preflight");
    let after_a_pass =
        can_start_sessions(&[full_pass, login_failed], NOW, CLAIM_LAUNCHABLE_MAX_AGE_MS)
            .expect_err("a broken login is not vouched for by an older pass");
    for refusal in [alone, after_a_pass] {
        assert_eq!(refusal.code, "preflight_failed", "{}", refusal.message);
        assert!(refusal.message.contains(LOGIN), "{}", refusal.message);
    }
}

// ---------------------------------------------------------------------------
// Provisioning

/// Only `env_manager_log` events are the worker's steps (spec §
/// "Provisioning and the container limit"); the event's `event_type` or its
/// payload's `type` names one. Another event whose payload carries a failed
/// `provision` step's fields, such as an assistant message quoting one, is
/// no step, so it can never refuse a launch as `capacity_refused`.
#[test]
fn only_env_manager_log_events_are_provision_steps() {
    let quoted = Event {
        sequence_num: Some(7),
        event_type: Some("assistant".into()),
        payload: json!({"type": "assistant", "data": {
            "content": "Too many tasks at once. Try again in a few minutes.",
            "extra": {"provision_error_category": "rate_limited",
                      "provision_limit_category": "org_container_limit",
                      "step_id": "provision", "step_status": "failed"}}}),
        ..Event::default()
    };
    assert_eq!(provision_outcome(std::slice::from_ref(&quoted), None), None);

    // A step named by its event_type alone is a step.
    let started = Event {
        sequence_num: Some(3),
        event_type: Some("env_manager_log".into()),
        payload: json!({"data": {
            "category": "init", "content": "Allocating sandbox", "level": "info",
            "extra": {"step_id": "provision", "step_status": "started"}}}),
        ..Event::default()
    };
    assert_eq!(
        provision_outcome(&[started, quoted], None),
        Some(ProvisionOutcome::Pending)
    );
}
