// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials share` / `ah credentials unshare` (milestone M7).
//!
//! Designates a team-shared credential under the authorized-refresher provenance
//! model: the credential is sealed into a [`ah_vault::SharedObject`] whose DEK is
//! wrapped to the team's Team Key (every member decrypts) and whose
//! `(secret-id, version, ciphertext, timestamp)` tuple is signed by the
//! **authorized refresher** with their Ed25519 identity key. Members verify that
//! signature before trusting a version (the authoritative guarantee; any
//! server-side ACL is advisory defense-in-depth).
//!
//! - `ah credentials share <account> --team <team> [--refresher <member>]` —
//!   default refresher is the sharer (this device's vault identity). A non-self
//!   `--refresher` is only accepted when this build can resolve that member's
//!   published Ed25519 key; otherwise it errors rather than silently weakening
//!   the guarantee.
//! - `ah credentials unshare <account> --team <team>` — removes the shared
//!   object + its per-secret refresher override (the Team Key is untouched).

#![allow(clippy::disallowed_methods)] // CLI prints to stdout/stderr.

use ah_credentials::{AccountRegistry, CredentialsConfig, storage::read_account_credentials};
use anyhow::{Context, Result};
use crossterm::style::Stylize;
use serde_json::json;
use std::io::Write;

/// Open the local vault, erroring out if no vault is enrolled on this host.
fn open_vault(config: &CredentialsConfig) -> Result<ah_vault::Vault> {
    let credentials_dir = config
        .storage_dir()
        .map_err(|e| anyhow::anyhow!("resolve credentials storage dir: {e}"))?;
    let vault = ah_vault::Vault::open(&credentials_dir);
    if !vault.is_initialized() {
        anyhow::bail!(
            "no vault on this device (run `ah login` first); sharing credentials requires an enrolled vault"
        );
    }
    Ok(vault)
}

/// Resolve the vault passphrase: explicit flag → `AH_VAULT_PASSPHRASE` → prompt.
fn resolve_vault_passphrase(provided: Option<String>) -> Result<String> {
    if let Some(p) = provided {
        return Ok(p);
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

/// `ah credentials share <account> --team <team> [--refresher <member>]`.
pub async fn run_share(
    config: &CredentialsConfig,
    account: &str,
    team: &str,
    refresher: Option<&str>,
    passphrase: Option<String>,
    json: bool,
) -> Result<()> {
    // Resolve the account + read its stored credential payload bytes.
    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;
    let acct = registry
        .find_account(account)
        .await
        .ok_or_else(|| anyhow::anyhow!("Account '{}' not found", account))?;
    let value = read_account_credentials(config, &acct, passphrase.as_deref())
        .await
        .with_context(|| format!("read credentials for account '{}'", acct.name))?;
    let plaintext = serde_json::to_vec(&value).context("serialize credential payload")?;

    let agent = acct.agent.cli_arg();

    // Open + unlock the vault (signing needs the identity Ed25519 key; unwrapping
    // the Team Key needs the identity X25519 key).
    let mut vault = open_vault(config)?;
    let pass = resolve_vault_passphrase(passphrase)?;
    vault.unlock(&pass).context("unlock vault")?;

    // The team must already exist and this user must be a member (so we can
    // unwrap the live Team Key with our identity X25519 key).
    let team_key = vault
        .unwrap_team_key_as_identity(team)
        .with_context(|| format!("unwrap Team Key for '{team}' (are you a member?)"))?;

    // Resolve the authorized refresher. Default = the sharer (this vault), named
    // by the member id matching this vault's identity on the team roster. A
    // non-self refresher requires that member's published Ed25519 key, which this
    // CLI build does not maintain a directory for — so we accept only the sharer
    // to keep the cryptographic guarantee honest rather than designating an
    // unverifiable key.
    let sharer_ed25519 = vault.identity_ed25519_public()?;
    let my_id = vault
        .my_member_id(team)
        .with_context(|| format!("resolve your member id on team '{team}'"))?;
    let designated_id = match refresher {
        None => my_id.clone(),
        Some(r) if r == my_id => my_id.clone(),
        Some(other) => anyhow::bail!(
            "this CLI build can only designate the sharer ('{my_id}') as the authorized \
             refresher; designating member '{other}' needs their published Ed25519 key, \
             which is not yet resolvable here. Omit --refresher to use yourself."
        ),
    };

    // Seal the credential as a SIGNED shared object: DEK wrapped to the Team Key,
    // tuple signed by the refresher's (our) Ed25519 identity key.
    let id = vault
        .seal_shared_credential_signed(
            team,
            &team_key,
            &acct.name,
            agent,
            &plaintext,
            &designated_id,
        )
        .context("seal signed shared credential")?;

    // Record the refresher designation so members can verify future refreshes
    // against the authorized published key.
    vault
        .set_team_secret_refresher(team, &id, &designated_id, sharer_ed25519)
        .context("designate authorized refresher")?;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "shared": acct.name,
                "agent": agent,
                "team": team,
                "object_id": id,
                "refresher": designated_id,
            }))?
        );
    } else {
        println!(
            "Shared {} ({}) with team {} (authorized refresher: {}).",
            acct.name.as_str().green(),
            agent,
            team.green(),
            designated_id
        );
    }
    Ok(())
}

/// `ah credentials unshare <account> --team <team>`.
pub async fn run_unshare(
    config: &CredentialsConfig,
    account: &str,
    team: &str,
    json: bool,
) -> Result<()> {
    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;
    let acct = registry
        .find_account(account)
        .await
        .ok_or_else(|| anyhow::anyhow!("Account '{}' not found", account))?;
    let agent = acct.agent.cli_arg();
    let object_id = ah_vault::object_id(&acct.name, agent);

    let mut vault = open_vault(config)?;
    let removed = vault.unshare_object(team, &object_id).context("unshare object")?;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "unshared": acct.name,
                "agent": agent,
                "team": team,
                "object_id": object_id,
                "removed": removed,
            }))?
        );
    } else if removed {
        println!(
            "Unshared {} ({}) from team {}.",
            acct.name.as_str().green(),
            agent,
            team.green()
        );
    } else {
        println!(
            "{} ({}) was not shared with team {}.",
            acct.name, agent, team
        );
    }
    Ok(())
}
