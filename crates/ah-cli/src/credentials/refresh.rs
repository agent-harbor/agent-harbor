// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials refresh <account> [--mode native|web]` (milestone M8).
//!
//! Runs the per-agent [refresh adapter](crate::credentials::refresh_adapter) to
//! mint a fresh credential, writes it back through the normal registry path, and
//! — when the account is shared to a team — signs + re-wraps the refreshed
//! version (M7 [`seal_shared_credential_signed`]) and queues it for sync.
//!
//! Freshness rule: a locally refreshed token is the authoritative copy. The
//! refreshed credential is written through the registry (overwriting the stored
//! payload) and the account is marked [`AccountStatus::Active`] with a bumped
//! `last_used`; the shared-object re-seal bumps the object's sync-state version,
//! so the locally minted version wins on the next push.
//!
//! ## Driving the adapter
//!
//! - [`RefreshMode::Web`] reuses the existing `ah credentials reauth --method
//!   web` machinery verbatim: it routes the agent's own login command through an
//!   Agent Harbor browser profile via
//!   [`web_reauth::build_web_acquisition_options`] and the `ah-agents`
//!   acquisition pipeline. The minted credential is read back from the registry.
//! - [`RefreshMode::Native`] runs the agent's native login flow unchanged.
//!
//! The shared-credential signing path ([`reseal_shared`]) is independent of how
//! the credential was minted, so it is exercised directly by the M8 vault test
//! with an in-memory (non-browser) credential.

#![allow(clippy::disallowed_methods)] // CLI prints to stdout/stderr.

use ah_agents::{
    AcquisitionOptions, claude::ClaudeAgent, codex::CodexAgent, cursor::CursorAgent,
    gemini::GeminiAgent,
};
use ah_credentials::{
    Account, AccountRegistry, AccountStatus, AgentSoftware, CredentialsConfig,
    storage::read_account_credentials,
};
use anyhow::{Context, Result, anyhow};
use chrono::Utc;
use crossterm::style::Stylize;
use serde_json::{Value, json};
use std::io::Write;

use crate::credentials::refresh_adapter::{RefreshMode, adapter_for_agent};
use crate::credentials::web_reauth;

/// Resolve the vault passphrase: explicit flag → `AH_VAULT_PASSPHRASE` → prompt.
fn resolve_vault_passphrase(provided: Option<&str>) -> Result<String> {
    if let Some(p) = provided {
        if !p.is_empty() {
            return Ok(p.to_string());
        }
    }
    if let Ok(v) = std::env::var("AH_VAULT_PASSPHRASE") {
        if !v.is_empty() {
            return Ok(v);
        }
    }
    eprint!("Vault passphrase: ");
    std::io::stderr().flush()?;
    let mut buf = String::new();
    std::io::stdin().read_line(&mut buf)?;
    let pass = buf.trim_end_matches(['\n', '\r']).to_string();
    if pass.is_empty() {
        anyhow::bail!("no vault passphrase provided");
    }
    Ok(pass)
}

/// Outcome of re-sealing a refreshed credential for the teams it is shared with.
#[derive(Debug, Default, Clone)]
pub struct ReshareReport {
    /// `(team_id, new_version)` for every team the refreshed credential was
    /// re-sealed + signed + queued for sync into.
    pub teams: Vec<(String, u64)>,
}

/// Re-seal a refreshed credential into every team it is shared with, signing the
/// new version with this vault's authorized-refresher identity and queuing it for
/// sync (M7 [`ah_vault::Vault::seal_shared_credential_signed`]).
///
/// Idempotent w.r.t. teams: a team that does not share `object_id` is skipped.
/// Returns the per-team bumped versions. The vault must be unlockable with
/// `vault_passphrase` (signing needs the identity Ed25519 key; unwrapping the
/// Team Key needs the identity X25519 key).
pub fn reseal_shared(
    vault: &mut ah_vault::Vault,
    vault_passphrase: &str,
    account: &str,
    agent: AgentSoftware,
    plaintext: &[u8],
) -> Result<ReshareReport> {
    let object_id = ah_vault::object_id(account, agent.cli_arg());

    // Discover which teams share this object (a per-secret refresher override was
    // set by `ah credentials share`).
    let shared_teams: Vec<String> = vault
        .list_team_ids()
        .context("list teams")?
        .into_iter()
        .filter(|t| vault.team_shares_object(t, &object_id).unwrap_or(false))
        .collect();

    if shared_teams.is_empty() {
        return Ok(ReshareReport::default());
    }

    vault.unlock(vault_passphrase).context("unlock vault for shared refresh")?;

    let mut report = ReshareReport::default();
    for team in shared_teams {
        let team_key = vault
            .unwrap_team_key_as_identity(&team)
            .with_context(|| format!("unwrap Team Key for '{team}' (are you a member?)"))?;
        let signer_id = vault
            .my_member_id(&team)
            .with_context(|| format!("resolve your member id on team '{team}'"))?;
        let id = vault
            .seal_shared_credential_signed(
                &team,
                &team_key,
                account,
                agent.cli_arg(),
                plaintext,
                &signer_id,
            )
            .with_context(|| format!("seal signed shared credential for '{team}'"))?;
        // The version the sync-state ledger now advances to for this object.
        let version = vault
            .read_sync_state()
            .ok()
            .and_then(|s| s.objects.get(&id).map(|o| o.version))
            .unwrap_or(0);
        report.teams.push((team, version));
    }
    Ok(report)
}

/// `ah credentials refresh <account> [--mode native|web]`.
#[allow(clippy::too_many_arguments)]
pub async fn run_refresh(
    config: &CredentialsConfig,
    identifier: &str,
    mode: RefreshMode,
    browser_profile: &str,
    timeout_seconds: u64,
    passphrase: Option<&str>,
    vault_passphrase: Option<&str>,
    json: bool,
) -> Result<()> {
    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;
    let account = registry
        .find_account(identifier)
        .await
        .ok_or_else(|| anyhow!("Account '{}' not found", identifier))?;

    // Confirm the agent has a refresh adapter (provider-login flow).
    if adapter_for_agent(account.agent).is_none() {
        anyhow::bail!(
            "Agent '{}' has no refreshable provider-login flow",
            account.agent.cli_arg()
        );
    }

    // Mint the fresh credential by driving the agent's login flow. The web mode
    // reuses the existing reauth wrapper (browser routed through an AH profile);
    // native runs the agent's own login. Both write the minted credential through
    // the registry via the acquisition pipeline.
    let web_options = match mode {
        RefreshMode::Native => None,
        RefreshMode::Web => Some(web_reauth::build_web_acquisition_options(
            config,
            &account.name,
            account.agent,
            browser_profile,
            timeout_seconds,
        )?),
    };

    let acq =
        run_agent_acquisition(&account, account.encrypted, passphrase, config, web_options).await?;

    // Freshness rule: the locally refreshed token is authoritative.
    let mut updated = account.clone();
    updated.status = if acq.acquisition.is_expired() {
        AccountStatus::Expired
    } else {
        AccountStatus::Active
    };
    updated.last_used = Utc::now();
    registry.remove_account_by_name_and_agent(&account.name, &account.agent).await?;
    registry.add_account(updated.clone()).await?;
    registry.save().await?;

    // Read back the freshly stored credential to feed the shared re-seal path.
    let fresh = read_account_credentials(config, &updated, passphrase)
        .await
        .with_context(|| format!("read refreshed credentials for '{}'", updated.name))?;

    let reshare = maybe_reseal_shared(config, &updated, &fresh, vault_passphrase)?;

    report_refresh(&updated.name, mode, browser_profile, &reshare, json)
}

/// Re-seal the refreshed credential for any teams it is shared with, but only
/// when a vault is enrolled on this host (otherwise this is a local-only
/// refresh and there is nothing to share). Returns an empty report when no
/// vault / no teams share the object.
fn maybe_reseal_shared(
    config: &CredentialsConfig,
    account: &Account,
    fresh: &Value,
    vault_passphrase: Option<&str>,
) -> Result<ReshareReport> {
    let credentials_dir = config
        .storage_dir()
        .map_err(|e| anyhow!("resolve credentials storage dir: {e}"))?;
    let mut vault = ah_vault::Vault::open(&credentials_dir);
    if !vault.is_initialized() {
        return Ok(ReshareReport::default());
    }

    let object_id = ah_vault::object_id(&account.name, account.agent.cli_arg());
    let shares = vault
        .list_team_ids()?
        .into_iter()
        .any(|t| vault.team_shares_object(&t, &object_id).unwrap_or(false));
    if !shares {
        return Ok(ReshareReport::default());
    }

    let pass = resolve_vault_passphrase(vault_passphrase)?;
    let plaintext = serde_json::to_vec(fresh).context("serialize refreshed credential")?;
    reseal_shared(&mut vault, &pass, &account.name, account.agent, &plaintext)
}

/// Drive the agent-specific acquisition (reused from the reauth flow) to mint and
/// store the refreshed credential.
async fn run_agent_acquisition(
    account: &Account,
    encrypted: bool,
    passphrase: Option<&str>,
    config: &CredentialsConfig,
    web_options: Option<AcquisitionOptions>,
) -> Result<crate::credentials::StoredAcquisition> {
    let service = crate::credentials::AcquisitionService::new(config.clone());
    macro_rules! acquire {
        ($agent:expr) => {
            service
                .acquire_and_store(&$agent, &account.name, encrypted, passphrase, web_options)
                .await
        };
    }
    match account.agent {
        AgentSoftware::Codex => acquire!(CodexAgent::new()),
        AgentSoftware::Claude => acquire!(ClaudeAgent::new()),
        AgentSoftware::CursorCli => acquire!(CursorAgent::new()),
        AgentSoftware::Gemini => acquire!(GeminiAgent::new()),
        other => anyhow::bail!("Agent '{}' does not support refresh", other.cli_arg()),
    }
}

fn report_refresh(
    account: &str,
    mode: RefreshMode,
    browser_profile: &str,
    reshare: &ReshareReport,
    json: bool,
) -> Result<()> {
    if json {
        let teams: Vec<Value> =
            reshare.teams.iter().map(|(t, v)| json!({ "team": t, "version": v })).collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "account": account,
                "status": "active",
                "mode": format!("{mode:?}"),
                "browser_profile": if mode == RefreshMode::Web { Some(browser_profile) } else { None },
                "reshared": teams,
            }))?
        );
    } else {
        println!("Refreshed {}", account.green());
        for (team, version) in &reshare.teams {
            println!(
                "  re-signed + queued for sync to team {} (version {})",
                team.as_str().green(),
                version
            );
        }
    }
    Ok(())
}
