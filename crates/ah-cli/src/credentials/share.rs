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
//!   `--refresher` is resolved against the platform **team membership directory**
//!   (M15): the CLI fetches that member's published Ed25519 key from
//!   `GET /api/v1/vault/teams/{team}/members` and binds it to the designation. If
//!   the member is not in the directory (or the key is malformed) it errors
//!   rather than silently weakening the guarantee.
//! - `ah credentials unshare <account> --team <team>` — removes the shared
//!   object + its per-secret refresher override (the Team Key is untouched).

#![allow(clippy::disallowed_methods)] // CLI prints to stdout/stderr.

use ah_credentials::{AccountRegistry, CredentialsConfig, storage::read_account_credentials};
use anyhow::{Context, Result};
use crossterm::style::Stylize;
use serde_json::json;

use crate::config::ConfigResult;
use crate::login::session::SessionStore;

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

/// A team member's published directory entry (M15), as returned by the platform
/// `GET /api/v1/vault/teams/{team}/members` endpoint. Public keys only.
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct DirectoryMember {
    member_id: String,
    ed25519_public: String,
    #[allow(dead_code)]
    x25519_public: String,
}

#[derive(Debug, serde::Deserialize)]
pub(crate) struct DirectoryResponse {
    members: Vec<DirectoryMember>,
}

/// `GET /api/v1/vault/teams/{team}/members` on `server` with the platform
/// session's bearer token. `member_id` only words the error. The client trusts
/// the server's catalog `ca_cert_file` ([`ah_rest_client::trust`]).
pub(crate) async fn fetch_team_directory(
    server: &str,
    access_token: &str,
    team: &str,
    member_id: &str,
) -> Result<DirectoryResponse> {
    let base = server.trim_end_matches('/');
    let url = format!("{base}/api/v1/vault/teams/{team}/members");
    let client = ah_rest_client::trust::client_builder(server)
        .build()
        .context("build the team directory HTTP client")?;
    let resp = client
        .get(&url)
        .header("authorization", format!("Bearer {access_token}"))
        .send()
        .await
        .with_context(|| format!("query team membership directory at {url}"))?;
    if !resp.status().is_success() {
        anyhow::bail!(
            "team membership directory query failed ({}): could not resolve --refresher '{member_id}' for team '{team}'",
            resp.status()
        );
    }
    resp.json().await.context("parse team membership directory response")
}

/// Resolve a member's **published Ed25519 public key** from the platform team
/// membership directory (M15).
///
/// Queries `GET /api/v1/vault/teams/{team}/members` against the platform server
/// resolved the same way `ah login`/`ah credentials sync` resolve it, using the
/// bearer token `ah login` stored for that server. Returns the 32-byte Ed25519
/// public key for `member_id`, erroring clearly when the member is absent from
/// the directory or its published key is malformed — never silently weakening
/// the authorized-refresher guarantee by designating an unverifiable key.
async fn resolve_refresher_key_from_directory(
    config: &ConfigResult,
    credentials_config: &CredentialsConfig,
    team: &str,
    member_id: &str,
    server_override: Option<&str>,
) -> Result<[u8; 32]> {
    let credentials_dir = credentials_config
        .storage_dir()
        .map_err(|e| anyhow::anyhow!("resolve credentials storage dir: {e}"))?;

    // Resolve server + bearer exactly like `ah credentials sync`.
    let server = crate::login::resolve_server(server_override, config)?;
    let session_path = SessionStore::path_in(&credentials_dir);
    let store = SessionStore::load(&session_path)?;
    let entry = store.get(&server).ok_or_else(|| {
        anyhow::anyhow!(
            "no platform session for {server}; run `ah login --server {server}` first \
             (designating a non-self --refresher needs the member directory)"
        )
    })?;

    let body = fetch_team_directory(&server, &entry.access_token, team, member_id).await?;

    let member = body.members.iter().find(|m| m.member_id == member_id).ok_or_else(|| {
        anyhow::anyhow!(
            "member '{member_id}' is not published in team '{team}'s directory; \
             have them run `ah login` + publish their keys, or omit --refresher to use yourself"
        )
    })?;

    let bytes = ah_vault::hex::decode(member.ed25519_public.trim()).map_err(|_| {
        anyhow::anyhow!(
            "member '{member_id}' has a malformed published Ed25519 key in the directory"
        )
    })?;
    let key: [u8; 32] = bytes.as_slice().try_into().map_err(|_| {
        anyhow::anyhow!(
            "member '{member_id}' published an Ed25519 key of the wrong length ({} bytes, expected 32)",
            bytes.len()
        )
    })?;
    Ok(key)
}

/// `ah credentials share <account> --team <team> [--refresher <member>]`.
#[allow(clippy::too_many_arguments)]
pub async fn run_share(
    config: &ConfigResult,
    credentials_config: &CredentialsConfig,
    account: &str,
    team: &str,
    refresher: Option<&str>,
    server: Option<&str>,
    passphrase: Option<String>,
    json: bool,
) -> Result<()> {
    // Resolve the account + read its stored credential payload bytes.
    let registry = AccountRegistry::new(credentials_config.clone());
    registry.load().await?;
    let acct = registry
        .find_account(account)
        .await
        .ok_or_else(|| anyhow::anyhow!("Account '{}' not found", account))?;
    let value = read_account_credentials(credentials_config, &acct, passphrase.as_deref())
        .await
        .with_context(|| format!("read credentials for account '{}'", acct.name))?;
    // A single-holder (rotating) login is never shared (decision Q61 of
    // `specs/Remote-LLM-Proxy.md`): every member decrypts a shared object and
    // the agent each member runs refreshes the login itself, so the first two
    // refreshes invalidate each other, whoever the authorized refresher is.
    // Refused before the vault is opened, so nothing is sealed.
    if ah_credentials::held::is_single_holder_login(acct.agent, acct.credential_kind, &value) {
        anyhow::bail!(
            "{}: {} is a rotating login, which is never shared with a team: every member \
             would hold the same refresh token, and the first refresh by one invalidates the \
             others. Share a long-lived token or an API key instead (for Claude, `ah \
             credentials mint claude`); nothing was shared",
            crate::credentials::vault_bridge::SINGLE_HOLDER_LOGIN_NOT_DISTRIBUTED,
            crate::credentials::vault_bridge::account_label(&acct.name, &acct.agent),
        );
    }
    let plaintext = serde_json::to_vec(&value).context("serialize credential payload")?;

    let agent = acct.agent.cli_arg();

    // Open + unlock the vault (signing needs the identity Ed25519 key; unwrapping
    // the Team Key needs the identity X25519 key).
    let mut vault = open_vault(credentials_config)?;
    crate::credentials::vault_unlock::unlock_vault(&mut vault, passphrase)
        .context("unlock vault")?;

    // The team must already exist and this user must be a member (so we can
    // unwrap the live Team Key with our identity X25519 key).
    let team_key = vault
        .unwrap_team_key_as_identity(team)
        .with_context(|| format!("unwrap Team Key for '{team}' (are you a member?)"))?;

    // Resolve the authorized refresher + the Ed25519 key its signed versions are
    // verified against. Default = the sharer (this vault), named by the member id
    // matching this vault's identity on the team roster, bound to this vault's own
    // published Ed25519 key. A non-self `--refresher` (M15) is resolved against
    // the platform membership directory: we fetch that member's PUBLISHED Ed25519
    // key and bind the designation to it, so members verify the refresher's signed
    // versions against the correct key — never an unverifiable one.
    let my_id = vault
        .my_member_id(team)
        .with_context(|| format!("resolve your member id on team '{team}'"))?;
    let (designated_id, refresher_ed25519) = match refresher {
        None => (my_id.clone(), vault.identity_ed25519_public()?),
        Some(r) if r == my_id => (my_id.clone(), vault.identity_ed25519_public()?),
        Some(other) => {
            let key = resolve_refresher_key_from_directory(
                config,
                credentials_config,
                team,
                other,
                server,
            )
            .await
            .with_context(|| {
                format!(
                    "resolve published Ed25519 key for --refresher '{other}' from the directory"
                )
            })?;
            (other.to_string(), key)
        }
    };

    // Persist the designation FIRST (member id + the resolved published Ed25519
    // key) so it is the key the object is signed for and verified against.
    let id = ah_vault::object_id(&acct.name, agent);
    vault
        .set_team_secret_refresher(team, &id, &designated_id, refresher_ed25519)
        .context("designate authorized refresher")?;

    // Seal the credential as a SIGNED shared object: DEK wrapped to the Team Key,
    // tuple signed by THIS vault's Ed25519 identity key. NOTE: this device can
    // only produce a valid signature when it IS the designated refresher — the
    // signature is over the bytes members verify against the designated key. When
    // designating a different member, this device cannot forge that member's
    // signature; the member produces the signed version themselves on a refresh.
    let _ = vault
        .seal_shared_credential_signed(
            team,
            &team_key,
            &acct.name,
            agent,
            &plaintext,
            &designated_id,
        )
        .context("seal signed shared credential")?;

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
