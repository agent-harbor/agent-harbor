// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The entitlement gate in the production selection path (`MAS-AREQ6`, M3).
//!
//! Drives `select_credential_with_load` itself, the function every launch goes
//! through, with real registry-shaped accounts and the in-memory limits source the
//! production code uses in tests. No mocks: the only inputs are the account
//! telemetry the verify and refresh paths write.

use ah_cli::agent::credential_selection::select_credential_with_load;
use ah_credentials::selection::LiveSessionCounts;
use ah_credentials::types::HealthTelemetry;
use ah_credentials::{Account, AgentSoftware, CredentialsConfig, InMemoryLimitSnapshots};
use chrono::{Duration, Utc};

fn codex_account(name: &str, plan: &str) -> Account {
    let mut account = Account::new(name.to_string(), AgentSoftware::Codex);
    account.telemetry = HealthTelemetry::new();
    account.telemetry.observe_plan_tier(plan, Utc::now());
    account
}

fn config(tmp: &tempfile::TempDir, mode: Option<&str>) -> CredentialsConfig {
    let mut cfg = CredentialsConfig {
        storage_path: Some(tmp.path().to_path_buf()),
        ..Default::default()
    };
    cfg.entitlement.mode = mode.map(str::to_string);
    cfg
}

async fn select(cfg: &CredentialsConfig, accounts: &[Account]) -> anyhow::Result<String> {
    let limits = InMemoryLimitSnapshots::new();
    let selected = select_credential_with_load(
        cfg,
        &AgentSoftware::Codex,
        accounts,
        None,
        &LiveSessionCounts::new(),
        &limits,
    )
    .await?;
    Ok(selected.account.name)
}

#[tokio::test]
async fn enforce_selects_the_entitled_account_over_a_free_one() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = config(&tmp, Some("enforce"));
    let accounts = [
        codex_account("codex-free", "free"),
        codex_account("codex-plus", "plus"),
    ];
    assert_eq!(select(&cfg, &accounts).await.unwrap(), "codex-plus");
}

#[tokio::test]
async fn enforce_fails_closed_when_only_an_unentitled_account_exists() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = config(&tmp, Some("enforce"));
    let accounts = [codex_account("codex-free", "free")];
    let err = select(&cfg, &accounts).await.unwrap_err();
    let text = format!("{err:#}");
    assert!(text.contains("entitlement_plan_lacks_agent"), "{text}");
    assert!(text.contains("codex-free"), "{text}");
}

#[tokio::test]
async fn advise_is_the_default_and_changes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = config(&tmp, None);
    // Under advise the free account stays a candidate, so the selection succeeds with
    // whichever account the policy scores. Only the report differs.
    let accounts = [codex_account("codex-free", "free")];
    assert_eq!(select(&cfg, &accounts).await.unwrap(), "codex-free");
}

#[tokio::test]
async fn a_downgrade_recorded_by_the_refresh_is_honoured_on_the_next_launch() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = config(&tmp, Some("enforce"));
    let mut downgraded = codex_account("codex-a", "pro");
    let earlier = Utc::now() - Duration::hours(3);
    downgraded.telemetry.observe_plan_tier("pro", earlier);
    // The id token now reads free: the change is recorded, as the refresh path does.
    downgraded.telemetry.observe_plan_tier("free", Utc::now());
    let stays = codex_account("codex-b", "plus");
    let accounts = [downgraded, stays];
    assert_eq!(select(&cfg, &accounts).await.unwrap(), "codex-b");
}

#[tokio::test]
async fn an_unknown_mode_is_refused_rather_than_guessed() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = config(&tmp, Some("on"));
    let accounts = [codex_account("codex-plus", "plus")];
    let err = select(&cfg, &accounts).await.unwrap_err();
    assert!(
        format!("{err:#}").contains("unknown entitlement mode"),
        "{err:#}"
    );
}
