// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_agents::{AcquisitionOptions, AcquisitionResult, CredentialAcquirer, run_acquisition};
use ah_credentials::{
    Account, AccountRegistry, AccountStatus, AgentSoftware, CredentialKind, CredentialsConfig,
    storage::write_account_credentials,
};
use anyhow::{Result, anyhow};
use chrono::Utc;

/// Helper that wires ah-agents acquisition to ah-credentials storage.
pub struct AcquisitionService {
    config: CredentialsConfig,
}

impl AcquisitionService {
    pub fn new(config: CredentialsConfig) -> Self {
        Self { config }
    }

    /// Run the agent-specific acquisition flow and persist the resulting credentials.
    pub async fn acquire_and_store<A: CredentialAcquirer>(
        &self,
        acquirer: &A,
        account_name: &str,
        encrypted: bool,
        passphrase: Option<&str>,
        options: Option<AcquisitionOptions>,
    ) -> Result<StoredAcquisition> {
        let temp_root = self.config.temp_dir()?;
        let opts = options.unwrap_or_else(|| AcquisitionOptions::with_temp_root(temp_root));

        let acquisition = run_acquisition(acquirer, opts).await?;
        self.store_acquired(
            account_name,
            map_agent_type(acquirer.agent_kind())?,
            acquisition,
            encrypted,
            passphrase,
        )
        .await
    }

    /// Run the agent-specific acquisition flow for an account that already
    /// exists and persist the new login as its credential file, without
    /// touching the registry (`ah credentials reauth`).
    ///
    /// The returned account is `existing` with a refreshed status and the
    /// kind [`recorded_login_kind`] derives from the new login (`None` when it
    /// is not executor-scoped); the caller decides what the registry records,
    /// because only it knows whether a kind change was confirmed. Nothing is
    /// written unless the acquisition produced a login, so a failed or
    /// cancelled login leaves the credential file as it was.
    pub async fn reacquire_and_store<A: CredentialAcquirer>(
        &self,
        acquirer: &A,
        existing: &Account,
        passphrase: Option<&str>,
        options: Option<AcquisitionOptions>,
    ) -> Result<StoredAcquisition> {
        let temp_root = self.config.temp_dir()?;
        let opts = options.unwrap_or_else(|| AcquisitionOptions::with_temp_root(temp_root));
        let acquisition = run_acquisition(acquirer, opts).await?;

        let mut account = existing.clone();
        account.status = if acquisition.is_expired() {
            AccountStatus::Expired
        } else {
            AccountStatus::Active
        };
        account.last_used = Utc::now();
        account.credential_kind = recorded_login_kind(&account.agent, &acquisition.credentials);
        let kdf = if account.encrypted {
            Some(self.config.kdf_params()?)
        } else {
            None
        };
        let credential_file = write_account_credentials(
            &self.config,
            &account,
            &acquisition.credentials,
            passphrase,
            kdf,
        )
        .await?;
        Ok(StoredAcquisition {
            account,
            credential_file,
            acquisition,
        })
    }

    /// Persist `credentials`, a login of `agent` obtained without running
    /// the agent (an API key the operator supplied, `ah credentials add
    /// amp`), exactly as an acquired login is persisted.
    pub async fn store_supplied(
        &self,
        account_name: &str,
        agent: AgentSoftware,
        credentials: serde_json::Value,
        encrypted: bool,
        passphrase: Option<&str>,
    ) -> Result<StoredAcquisition> {
        let acquisition = AcquisitionResult {
            credentials,
            expires_at: None,
            temp_home: std::path::PathBuf::new(),
        };
        self.store_acquired(account_name, agent, acquisition, encrypted, passphrase)
            .await
    }

    /// Write the registry entry and the credential file of `acquisition`.
    async fn store_acquired(
        &self,
        account_name: &str,
        agent: AgentSoftware,
        acquisition: AcquisitionResult,
        encrypted: bool,
        passphrase: Option<&str>,
    ) -> Result<StoredAcquisition> {
        let mut account = Account::new(account_name.to_string(), agent);
        account.encrypted = encrypted;
        account.status = if acquisition.is_expired() {
            AccountStatus::Expired
        } else {
            AccountStatus::Active
        };
        account.last_used = Utc::now();
        // An acquired login is the agent's own OAuth login, which usually
        // carries a refresh token: record it as executor-scoped, exactly as
        // `ah credentials import` records an imported login.
        account.credential_kind = recorded_login_kind(&account.agent, &acquisition.credentials);

        let registry = AccountRegistry::new(self.config.clone());
        registry.load().await?;
        registry.add_account(account.clone()).await?;
        registry.save().await?;
        // The name is stored again: a removal of it recorded while the vault
        // was locked must not be sealed over the added account.
        crate::credentials::vault_bridge::drop_pending_removal(
            &self.config,
            &account.name,
            &account.agent,
        )?;

        let kdf = if encrypted {
            Some(self.config.kdf_params()?)
        } else {
            None
        };

        let credential_file = write_account_credentials(
            &self.config,
            &account,
            &acquisition.credentials,
            passphrase,
            kdf,
        )
        .await?;

        Ok(StoredAcquisition {
            account,
            credential_file,
            acquisition,
        })
    }
}

/// The `credential_kind` to record for a credential taken from an agent's own
/// login (`ah credentials add` acquires one, `ah credentials import` copies
/// one).
///
/// Such a login usually carries a refresh token, often nested (agy
/// `token.refresh_token`, Grok `<issuer>::<client>.refresh_token`, Codex
/// `tokens.refresh_token`), so the payload is classified with
/// [`CredentialKind::classify_deep`], which asks the provider table
/// ([`ah_credentials::RefreshTokenSemantics::of`]) whether that refresh token
/// rotates. An executor-scoped kind (`rotating-token`, `browser-session`) is
/// returned so the account is never treated as a shareable key, and so
/// `add`/`import` can warn about or hold back syncing it. Any other payload,
/// including a Google login (agy, Gemini CLI) whose refresh token does not
/// rotate, returns `None` and keeps an unrecorded kind: recording a shared
/// kind would change how a launch treats the account (see `credential_kind`
/// in `agent/start.rs`). Such an account is sealed like an API key, and
/// `push` decides from the same table that it is not rotating.
///
/// Spec: `specs/Credential-Minting-and-Sync.md` §"Sync Policy by Credential
/// Tier".
pub fn recorded_login_kind(
    agent: &AgentSoftware,
    credentials: &serde_json::Value,
) -> Option<CredentialKind> {
    let classified = CredentialKind::classify_deep(agent, credentials);
    classified.requires_executor_scope().then_some(classified)
}

fn map_agent_type(kind: &str) -> Result<AgentSoftware> {
    // Use centralized FromStr parsing
    let software: AgentSoftware = kind.parse().map_err(|e| anyhow!("{}", e))?;

    // Validate that this agent supports credential acquisition
    if !software.supports_credentials() {
        return Err(anyhow!(
            "Agent '{}' does not support credential acquisition. Supported agents: {}",
            kind,
            AgentSoftware::credential_capable_variants()
                .iter()
                .map(|a| a.cli_arg())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    Ok(software)
}

/// Summary of a persisted acquisition.
pub struct StoredAcquisition {
    pub account: Account,
    pub credential_file: std::path::PathBuf,
    pub acquisition: AcquisitionResult,
}
