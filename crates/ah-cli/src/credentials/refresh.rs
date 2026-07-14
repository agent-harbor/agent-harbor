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
use ah_ampa_ui_adapter_sdk::{BrowserPrimitive, Primitive};
use ah_credentials::{
    Account, AccountRegistry, AccountStatus, AgentSoftware, CredentialsConfig,
    storage::read_account_credentials,
};
use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;
use crossterm::style::Stylize;
use serde_json::{Value, json};
use std::io::Write;

use crate::credentials::refresh_adapter::{
    LoginInput, RefreshMode, adapter_for_agent, service_adapter,
};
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

// =============================================================================
// Service-keyed refresh — `ah credentials refresh --service <svc>` (EX1 / D7).
// =============================================================================

/// Outcome of refreshing a **named service credential** (EX1): the vault object
/// id the freshly minted secret was sealed under, plus its `(name, service)`.
#[derive(Debug, Clone)]
pub struct ServiceRefreshReport {
    /// The service-credential name (e.g. `figma-pat`).
    pub name: String,
    /// The service it belongs to (e.g. `figma`).
    pub service: String,
    /// The sealed vault object id ([`ah_vault::svc_object_id`]).
    pub object_id: String,
}

/// Drive a **service's** provider login through an injectable AMPA [`Primitive`]
/// to mint a fresh secret, then seal it back into the vault via
/// [`ah_vault::Vault::seal_service_credential`] — the EX1 `(name, service)`
/// path. This is the service-keyed analogue of [`run_refresh`], generalizing the
/// agent-login refresh to a named service credential (Extras §"Credential
/// Integration"; the Figma PAT is the first).
///
/// The `primitive` argument is the **injectable seam**: production binds the real
/// `ah browser`/`ah desktop` primitive over the profile's session (see
/// [`run_service_refresh`]), while the deterministic tests inject a mock login
/// page. The navigate→type→click→eval driving logic (shared with the agent-login
/// adapters via [`crate::credentials::refresh_adapter`]) and the vault write-back
/// are identical for both — no test-only special case in production code.
pub async fn refresh_service_credential_via_primitive(
    config: &CredentialsConfig,
    primitive: &dyn Primitive,
    service: &str,
    name: &str,
    bound_profile: &str,
    input: &LoginInput,
    vault_passphrase: Option<&str>,
) -> Result<ServiceRefreshReport> {
    let adapter = service_adapter(service)
        .ok_or_else(|| anyhow!("service '{service}' has no refreshable provider-login flow"))?;

    // Mint the fresh secret by driving the provider login through the primitive.
    let minted = adapter
        .extract_via_primitive(primitive, bound_profile, input)
        .await
        .with_context(|| format!("drive {service} provider login to mint a fresh credential"))?;
    let plaintext = serde_json::to_vec(&minted).context("serialize minted service credential")?;

    // Write the minted secret back into the vault (the EX1 seal path).
    let credentials_dir = config
        .storage_dir()
        .map_err(|e| anyhow!("resolve credentials storage dir: {e}"))?;
    let mut vault = ah_vault::Vault::open(&credentials_dir);
    if !vault.is_initialized() {
        bail!(
            "no vault on this device (run `ah login` first); service credentials require an enrolled vault"
        );
    }
    let pass = resolve_vault_passphrase(vault_passphrase)?;
    vault.unlock(&pass).context("unlock vault for service refresh")?;
    let object_id = vault
        .seal_service_credential(name, service, &plaintext)
        .with_context(|| format!("seal refreshed service credential '{name}' for '{service}'"))?;

    Ok(ServiceRefreshReport {
        name: name.to_string(),
        service: service.to_string(),
        object_id,
    })
}

/// `ah credentials refresh --service <svc> --credential <name>`.
///
/// Production seam: bind the **real** browser primitive
/// ([`BrowserPrimitive`], backed by an `ah browser`/`ah desktop` session over
/// the Agent Harbor browser profile) and drive the service's provider login
/// through it, then seal the minted secret into the vault. The deterministic
/// tests exercise the same logic through
/// [`refresh_service_credential_via_primitive`] with an injected mock login
/// page — the only difference is which [`Primitive`] backs the flow.
#[allow(clippy::too_many_arguments)]
pub async fn run_service_refresh(
    config: &CredentialsConfig,
    service: &str,
    name: &str,
    browser_profile: &str,
    input: LoginInput,
    vault_passphrase: Option<&str>,
    json: bool,
) -> Result<()> {
    // The real `ah browser` primitive is bound to the profile's session handle;
    // in this CLI build it drives the live browser runtime (the same runtime the
    // agent-login `refresh --method web` flow routes through an AH profile).
    let primitive = BrowserPrimitive::new(browser_profile.to_string());
    let report = refresh_service_credential_via_primitive(
        config,
        &primitive,
        service,
        name,
        browser_profile,
        &input,
        vault_passphrase,
    )
    .await?;
    report_service_refresh(&report, json)
}

fn report_service_refresh(report: &ServiceRefreshReport, json: bool) -> Result<()> {
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "action": "refreshed",
                "name": report.name,
                "service": report.service,
                "object_id": report.object_id,
            }))?
        );
    } else {
        println!(
            "Refreshed service credential '{}' for service '{}' into the vault [{}].",
            report.name.as_str().green(),
            report.service.as_str().green(),
            report.object_id
        );
    }
    Ok(())
}
