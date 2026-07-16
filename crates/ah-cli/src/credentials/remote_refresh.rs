// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials refresh <account> --remote --executor <id>` (milestone M9).
//!
//! ## What "remote refresh" is
//!
//! The spec (§"Local vs. remote refresh") is explicit that *the automation
//! script is identical* to the local M8 path — only the host/display differs:
//! the per-agent [refresh adapter](crate::credentials::refresh_adapter) runs on a
//! named **executor**, and the user drives its login viewport interactively
//! through the existing **WebUI remote desktop** (RustDesk on macOS/Windows,
//! wayvnc/CDP screencast on Linux — see `Computer-Use.md`). On completion the
//! refreshed credential is captured *from the executor* and pushed to the vault.
//!
//! This module is the thin orchestration layer; it owns no crypto and no new
//! transport. It reuses three existing pieces.
//!
//! - **Executor selection + the adapter contract.** The same
//!   [`adapter_for_agent`](crate::credentials::refresh_adapter::adapter_for_agent)
//!   / [`RefreshAdapter`](crate::credentials::refresh_adapter::RefreshAdapter)
//!   M8 surface decides whether the agent is refreshable and which provider
//!   login backs it. The adapter *runs on the executor*; here we only address it.
//! - **The WebUI remote-desktop surface.** The provider-neutral
//!   [`RemoteViewConfig`] contract from [`ah_domain_types::remote_view`] (the
//!   same types the request-scoped login surface uses). We surface the
//!   executor's viewport URL so the operator can complete the login
//!   interactively.
//! - **The M7-signed re-seal path.** Once the executor reports the minted
//!   credential, it is written through the registry and, when shared, re-sealed
//!   and **signed by the authorized refresher** and queued for sync via the M8
//!   [`reseal_shared`](crate::credentials::refresh::reseal_shared) production
//!   path. This is what enforces the permission guarantee (see below).
//!
//! ## Permission enforcement (the key M9 guarantee)
//!
//! Only a credential's **authorized refresher** (M7) may produce a version that
//! members will accept. The remote path does **not** invent a new ACL: it routes
//! the minted credential through [`reseal_shared`], which signs the new version
//! with *this vault's* Ed25519 identity key. Members verify that signature
//! against the team's **published authorized-refresher key**
//! ([`SharedObject::verify_provenance`](ah_vault::SharedObject::verify_provenance)).
//!
//! Therefore a remote-desktop **operator who is not the authorized refresher**
//! cannot mint an accepted credential: even though they can drive the executor's
//! browser and produce a signed object, their signature is under *their* key, not
//! the authorized refresher's, so every member's provenance gate rejects it. The
//! guarantee is the signature the server cannot forge, exactly as the local M8
//! path. The runnable proof lives in
//! `ah-vault`'s `test_remote_operator_without_refresher_role_blocked`.
//!
//! ## Executor transport abstraction
//!
//! The concrete "executor running the adapter" is addressed through the
//! [`ExecutorRefreshEndpoint`] trait: launch the adapter (returning the viewport
//! the operator connects to) and, on completion, capture the minted credential.
//! The production implementation [`HttpExecutorEndpoint`] speaks to an executor
//! over `reqwest` (the same HTTP transport `ah-rest-client` uses). Driving a real
//! executor + remote desktop is not available headless, so the e2e test exercises
//! this exact path against an in-process axum mock that stands in for the executor
//! (see `crates/ah-cli/tests/remote_refresh_m9.rs`).

#![allow(clippy::disallowed_methods)] // CLI prints to stdout/stderr.

use ah_credentials::{
    Account, AccountRegistry, AccountStatus, CredentialsConfig, storage::write_account_credentials,
};
use ah_domain_types::remote_view::{RemoteViewConfig, RemoteViewProvider};
use anyhow::{Context, Result, anyhow};
use async_trait::async_trait;
use chrono::Utc;
use crossterm::style::Stylize;
use serde_json::{Value, json};
use thiserror::Error;

use crate::credentials::refresh::{ReshareReport, reseal_shared};
use crate::credentials::refresh_adapter::{RefreshMode, adapter_for_agent};

/// Errors specific to driving a refresh on a remote executor.
#[derive(Debug, Error)]
pub enum RemoteRefreshError {
    /// The executor rejected or failed the launch/capture request.
    #[error("executor '{executor}' refresh transport error: {message}")]
    Transport {
        /// The executor id the request targeted.
        executor: String,
        /// A human-readable description of the failure.
        message: String,
    },
    /// The executor reported success but returned no credential payload.
    #[error("executor '{executor}' returned no refreshed credential")]
    NoCredential {
        /// The executor id the request targeted.
        executor: String,
    },
    /// The captured credential was not a JSON object (the registry stores JSON
    /// objects).
    #[error("refreshed credential captured from executor is not a JSON object")]
    NotJsonObject,
}

/// A launched remote-refresh session on an executor: the viewport the operator
/// connects to (surfaced via the WebUI remote desktop) plus the session handle
/// used to capture the result.
#[derive(Debug, Clone)]
pub struct RemoteRefreshSession {
    /// The executor id the adapter is running on.
    pub executor: String,
    /// Opaque session id minted by the executor for this refresh run.
    pub session_id: String,
    /// The remote-desktop connection config for the operator's WebUI client.
    /// Provider-neutral (RustDesk baseline); carries the web client URL the UI
    /// opens to show the executor's viewport.
    pub remote_view: RemoteViewConfig,
}

impl RemoteRefreshSession {
    /// The viewport URL the operator opens in the WebUI to drive the login, if
    /// the executor published one.
    pub fn viewport_url(&self) -> Option<&str> {
        self.remote_view.web_client_url.as_deref()
    }
}

/// Abstraction over "the executor running the refresh adapter". Production speaks
/// HTTP ([`HttpExecutorEndpoint`]); the e2e test drives an in-process axum mock
/// that stands in for the executor, so the select → launch → capture → sign →
/// push path is genuinely exercised without a live executor + remote desktop.
#[async_trait]
pub trait ExecutorRefreshEndpoint: Send + Sync {
    /// Launch the per-agent refresh adapter on the executor for `account`/`agent`
    /// in the given [`RefreshMode`], returning the remote-desktop viewport the
    /// operator connects to. The adapter runs *on the executor*.
    async fn launch(
        &self,
        account: &str,
        agent: &str,
        mode: RefreshMode,
    ) -> Result<RemoteRefreshSession, RemoteRefreshError>;

    /// Wait for the operator to complete the interactive login on the executor's
    /// viewport, then capture the freshly minted credential from the executor.
    /// Returns the credential as the JSON object the registry stores.
    async fn capture(&self, session: &RemoteRefreshSession) -> Result<Value, RemoteRefreshError>;
}

/// Production executor endpoint: addresses an executor over HTTP (the same
/// transport family as `ah-rest-client`). The executor exposes a small
/// refresh-session surface:
///
/// - `POST {base}/refresh/launch` `{account, agent, mode}` →
///   `{session_id, remote_view}` (the adapter is launched on the executor and a
///   RustDesk/VNC/CDP viewport is published);
/// - `POST {base}/refresh/capture` `{session_id}` → `{credential}` (blocks until
///   the operator finishes, then returns the minted credential).
///
/// A bearer token (the platform session token, like the vault-sync client) is
/// attached when present.
pub struct HttpExecutorEndpoint {
    http: reqwest::Client,
    /// Base URL of the executor's refresh surface, e.g.
    /// `https://executor-7.internal/api/v1/executors/<id>`.
    base_url: String,
    /// The executor id (for diagnostics / the returned session).
    executor: String,
    /// Optional bearer token for the executor's authenticated endpoints.
    bearer: Option<String>,
}

impl HttpExecutorEndpoint {
    /// Construct an HTTP executor endpoint for `executor` at `base_url`.
    pub fn new(
        executor: impl Into<String>,
        base_url: impl Into<String>,
        bearer: Option<String>,
    ) -> Self {
        Self {
            http: reqwest::Client::new(),
            base_url: base_url.into(),
            executor: executor.into(),
            bearer,
        }
    }

    fn transport_err(&self, message: impl Into<String>) -> RemoteRefreshError {
        RemoteRefreshError::Transport {
            executor: self.executor.clone(),
            message: message.into(),
        }
    }

    fn with_bearer(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.bearer {
            Some(token) => req.bearer_auth(token),
            None => req,
        }
    }
}

#[async_trait]
impl ExecutorRefreshEndpoint for HttpExecutorEndpoint {
    async fn launch(
        &self,
        account: &str,
        agent: &str,
        mode: RefreshMode,
    ) -> Result<RemoteRefreshSession, RemoteRefreshError> {
        let url = format!("{}/refresh/launch", self.base_url.trim_end_matches('/'));
        let body = json!({
            "account": account,
            "agent": agent,
            "mode": format!("{mode:?}").to_lowercase(),
        });
        let resp = self
            .with_bearer(self.http.post(&url).json(&body))
            .send()
            .await
            .map_err(|e| self.transport_err(format!("launch request failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(self.transport_err(format!("launch returned HTTP {}", resp.status())));
        }
        let value: Value = resp
            .json()
            .await
            .map_err(|e| self.transport_err(format!("decode launch response: {e}")))?;

        let session_id = value
            .get("session_id")
            .and_then(Value::as_str)
            .ok_or_else(|| self.transport_err("launch response missing session_id"))?
            .to_string();
        let remote_view: RemoteViewConfig = value
            .get("remote_view")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| self.transport_err(format!("decode remote_view: {e}")))?
            .unwrap_or_else(|| RemoteViewConfig {
                provider: RemoteViewProvider::Rustdesk,
                server_endpoint: String::new(),
                host_id: self.executor.clone(),
                access_token: None,
                web_client_url: None,
            });

        Ok(RemoteRefreshSession {
            executor: self.executor.clone(),
            session_id,
            remote_view,
        })
    }

    async fn capture(&self, session: &RemoteRefreshSession) -> Result<Value, RemoteRefreshError> {
        let url = format!("{}/refresh/capture", self.base_url.trim_end_matches('/'));
        let body = json!({ "session_id": session.session_id });
        let resp = self
            .with_bearer(self.http.post(&url).json(&body))
            .send()
            .await
            .map_err(|e| self.transport_err(format!("capture request failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(self.transport_err(format!("capture returned HTTP {}", resp.status())));
        }
        let value: Value = resp
            .json()
            .await
            .map_err(|e| self.transport_err(format!("decode capture response: {e}")))?;
        let credential =
            value
                .get("credential")
                .cloned()
                .ok_or_else(|| RemoteRefreshError::NoCredential {
                    executor: self.executor.clone(),
                })?;
        if credential.is_null() {
            return Err(RemoteRefreshError::NoCredential {
                executor: self.executor.clone(),
            });
        }
        if !credential.is_object() {
            return Err(RemoteRefreshError::NotJsonObject);
        }
        Ok(credential)
    }
}

/// Report of a completed remote refresh, for human / JSON output.
#[derive(Debug, Clone)]
pub struct RemoteRefreshReport {
    /// The account that was refreshed.
    pub account: String,
    /// The executor the adapter ran on.
    pub executor: String,
    /// The remote-desktop viewport URL the operator used (if published).
    pub viewport_url: Option<String>,
    /// Per-team re-seal report (which teams got the signed refreshed version).
    pub reshare: ReshareReport,
}

/// `ah credentials refresh <account> --remote --executor <id>`.
///
/// Orchestrates the remote refresh against the provided
/// [`ExecutorRefreshEndpoint`]: confirm the agent is refreshable, launch the
/// adapter on the executor + surface the viewport, capture the minted credential,
/// write it through the registry, and (when shared) sign + re-wrap it for the
/// team via the M7-signed [`reseal_shared`] path.
#[allow(clippy::too_many_arguments)]
pub async fn run_remote_refresh(
    config: &CredentialsConfig,
    endpoint: &dyn ExecutorRefreshEndpoint,
    identifier: &str,
    executor_id: &str,
    mode: RefreshMode,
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

    // Reuse the M8 adapter contract to confirm the agent is refreshable. The
    // adapter itself runs on the executor; we only gate on its presence here.
    if adapter_for_agent(account.agent).is_none() {
        anyhow::bail!(
            "Agent '{}' has no refreshable provider-login flow",
            account.agent.cli_arg()
        );
    }

    // 1. Launch the adapter on the executor and surface the WebUI viewport.
    let session = endpoint
        .launch(&account.name, account.agent.cli_arg(), mode)
        .await
        .context("launch refresh adapter on executor")?;

    if !json {
        println!(
            "Launched remote refresh for {} on executor {}",
            account.name.as_str().green(),
            session.executor.as_str().green()
        );
        match session.viewport_url() {
            Some(url) => println!("  open the remote desktop viewport: {}", url.cyan()),
            None => println!(
                "  remote desktop host: {} (id {})",
                session.remote_view.server_endpoint, session.remote_view.host_id
            ),
        }
        println!("  complete the provider login in the viewport; waiting for completion...");
    }

    // 2. Wait for the operator to complete the login, then capture the credential.
    let captured = endpoint.capture(&session).await.context("capture refreshed credential")?;

    // 3. Freshness rule: the refreshed token is authoritative. Write it through
    //    the normal registry path (same as the local M8 flow).
    let fresh = persist_refreshed(config, &registry, &account, &captured, passphrase).await?;

    // 4. When the account is shared, sign + re-wrap the new version for each team
    //    via the M7-signed path. This is the permission boundary: the signature
    //    is under THIS vault's authorized-refresher identity, so a non-refresher
    //    operator cannot produce a version members accept.
    let reshare = maybe_reseal_shared_remote(config, &fresh, &captured, vault_passphrase)?;

    let report = RemoteRefreshReport {
        account: fresh.name.clone(),
        executor: session.executor.clone(),
        viewport_url: session.viewport_url().map(str::to_string),
        reshare,
    };
    report_remote_refresh(&report, executor_id, json)
}

/// Write the captured credential through the registry and mark the account
/// active (freshness rule), returning the updated account.
async fn persist_refreshed(
    config: &CredentialsConfig,
    registry: &AccountRegistry,
    account: &Account,
    captured: &Value,
    passphrase: Option<&str>,
) -> Result<Account> {
    if !captured.is_object() {
        return Err(RemoteRefreshError::NotJsonObject.into());
    }
    let mut updated = account.clone();
    updated.status = AccountStatus::Active;
    updated.last_used = Utc::now();
    registry.remove_account_by_name_and_agent(&account.name, &account.agent).await?;
    registry.add_account(updated.clone()).await?;
    registry.save().await?;

    write_account_credentials(config, &updated, captured, passphrase, None)
        .await
        .with_context(|| format!("store refreshed credentials for '{}'", updated.name))?;
    Ok(updated)
}

/// Re-seal the refreshed credential for any teams it is shared with — only when a
/// vault is enrolled and the object is actually shared. Mirrors the local M8
/// `maybe_reseal_shared`, reusing the same `reseal_shared` production path so the
/// new version is signed by the authorized refresher and queued for sync.
fn maybe_reseal_shared_remote(
    config: &CredentialsConfig,
    account: &Account,
    captured: &Value,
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
    let plaintext = serde_json::to_vec(captured).context("serialize refreshed credential")?;
    reseal_shared(&mut vault, &pass, &account.name, account.agent, &plaintext)
}

/// Resolve the vault passphrase: explicit flag → `AH_VAULT_PASSPHRASE` → prompt.
/// Mirrors the local refresh helper; the remote path needs the same identity key
/// to sign the refreshed version as the authorized refresher.
fn resolve_vault_passphrase(provided: Option<&str>) -> Result<String> {
    use std::io::Write;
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

fn report_remote_refresh(
    report: &RemoteRefreshReport,
    executor_id: &str,
    json: bool,
) -> Result<()> {
    if json {
        let teams: Vec<Value> = report
            .reshare
            .teams
            .iter()
            .map(|(t, v)| json!({ "team": t, "version": v }))
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "account": report.account,
                "status": "active",
                "remote": true,
                "executor": executor_id,
                "viewport_url": report.viewport_url,
                "reshared": teams,
            }))?
        );
    } else {
        println!(
            "Refreshed {} on executor {}",
            report.account.as_str().green(),
            executor_id.green()
        );
        for (team, version) in &report.reshare.teams {
            println!(
                "  re-signed + queued for sync to team {} (version {})",
                team.as_str().green(),
                version
            );
        }
    }
    Ok(())
}
