// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable references to existing credential accounts, not copies of secrets.
//!
//! Session supervision freezes the account selected at admission. Recovery must
//! not rerun the interactive/default/most-recent account selection algorithm:
//! doing so could resume somebody else's provider identity. The registry's
//! canonical `(name, agent)` pair plus its creation timestamp distinguish the
//! selected account from a later account recreated under the same name.
//!
//! These are borrowed references in the caller's authorized credential store.
//! Resolving one never imports an account, unlocks a vault, allocates a secret,
//! or grants access to a different store. The launch/recovery authority supplies
//! that store's [`CredentialsConfig`]; the reference cannot supply a path.
//! Native token freshness/projection remains the launcher's responsibility.
//!
//! Contract: `specs/Public/Agent-Session-Supervision.md` §3 and
//! `specs/Public/Credentials-Management.md` account identity and storage policy.

use crate::{Account, AccountRegistry, AgentSoftware, CredentialsConfig};
use ah_domain_types::{BlockedRecovery, BlockedRecoveryKind};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

const ACCOUNT_REFERENCE_PREFIX: &str = "credential-ref:account/v1/";

/// A secret-free, creation-bound identity in an already-authorized account store.
///
/// Construction and deserialization enforce canonical wire spelling, rejecting
/// paths, unknown versions, extra fields and agent aliases. Registry resolution
/// uses exact account names and never follows account aliases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AccountCredentialReference {
    account_name: String,
    agent: AgentSoftware,
    created: DateTime<Utc>,
}

/// Safe public failure classification for credential-dependent recovery.
///
/// Deliberately retains neither parser input nor the underlying I/O/JSON/TOML
/// error: such errors can embed secret file contents. None of these errors is
/// completion proof or permission to select a different account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CredentialReferenceError {
    #[error("invalid canonical account credential reference")]
    InvalidReference,
    #[error("the recorded credential account is unavailable; restore that account before resuming")]
    AccountMissing,
    #[error(
        "the recorded credential account binding changed; an authorized credential transition is required"
    )]
    AccountChanged,
    #[error("the recorded credential account is locked; unlock that account before resuming")]
    Locked,
    #[error(
        "the recorded credential store or payload is unreadable; restore access before resuming"
    )]
    Unavailable,
}

impl CredentialReferenceError {
    /// Project a non-terminal supervisor blocker without leaking secret data.
    pub fn recovery_blocker(self) -> BlockedRecovery {
        BlockedRecovery {
            kind: BlockedRecoveryKind::CredentialUnavailable,
            public_reason: self.to_string(),
            retryable: true,
            automatic_attempts_exhausted: false,
        }
    }
}

impl AccountCredentialReference {
    /// Freeze an already-selected registry account without reading its secret.
    pub fn new(account: &Account) -> Result<Self, CredentialReferenceError> {
        crate::validation::validate_account_name(&account.name)
            .and_then(|()| crate::validation::validate_agent_type(&account.agent))
            .map_err(|_| CredentialReferenceError::InvalidReference)?;
        Ok(Self {
            account_name: account.name.clone(),
            agent: account.agent,
            created: account.created,
        })
    }

    /// Canonical registry name (not a user-provided alias).
    pub fn account_name(&self) -> &str {
        &self.account_name
    }

    /// Agent family bound to the selected account.
    pub fn agent(&self) -> AgentSoftware {
        self.agent
    }

    /// Reopen the registry and find precisely the admitted account.
    ///
    /// The expected agent is supplied by the execution profile, not inferred
    /// from the reference. This prevents a changed binding from selecting a
    /// different software/account pair. Reauthentication or token refresh of
    /// the same account is allowed; deletion/recreation under its name is not.
    /// Status metadata is not a usability or completion proof: as with explicit
    /// initial account selection, a provider may refresh an expired token. The
    /// existing credential/proxy integration decides whether it can be used.
    pub async fn resolve_account(
        &self,
        config: &CredentialsConfig,
        expected_agent: AgentSoftware,
    ) -> Result<Account, CredentialReferenceError> {
        if self.agent != expected_agent {
            return Err(CredentialReferenceError::AccountChanged);
        }
        let registry = AccountRegistry::new(config.clone());
        registry.load().await.map_err(|_| CredentialReferenceError::Unavailable)?;
        let account = registry
            .find_account_by_name_and_agent(&self.account_name, &self.agent)
            .await
            .ok_or(CredentialReferenceError::AccountMissing)?;
        if account.created != self.created {
            return Err(CredentialReferenceError::AccountChanged);
        }
        Ok(account)
    }

    /// Read the exact account's current registry payload using existing storage
    /// and optional per-account encryption. No ambient account selection or
    /// automatic unlock occurs. A launcher that supports native token refresh
    /// should still apply its existing same-account freshness/projection rules.
    pub async fn read_credentials(
        &self,
        config: &CredentialsConfig,
        expected_agent: AgentSoftware,
        passphrase: Option<&str>,
    ) -> Result<serde_json::Value, CredentialReferenceError> {
        let account = self.resolve_account(config, expected_agent).await?;
        if account.encrypted && passphrase.is_none() {
            return Err(CredentialReferenceError::Locked);
        }
        let material = crate::storage::read_account_credentials(config, &account, passphrase)
            .await
            .map_err(|_| CredentialReferenceError::Unavailable)?;
        // A replacement during the read must not be mistaken for the original
        // account. This is a validation boundary, not a claim that the registry
        // and native credential files support an atomic cross-file snapshot.
        let current = self.resolve_account(config, expected_agent).await?;
        if current.encrypted != account.encrypted {
            return Err(CredentialReferenceError::Unavailable);
        }
        Ok(material)
    }
}

impl fmt::Display for AccountCredentialReference {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{ACCOUNT_REFERENCE_PREFIX}{}/{}/{}",
            self.agent.cli_arg(),
            self.account_name,
            self.created.to_rfc3339_opts(SecondsFormat::Nanos, true)
        )
    }
}

impl FromStr for AccountCredentialReference {
    type Err = CredentialReferenceError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let invalid = CredentialReferenceError::InvalidReference;
        // Bound work before parsing untrusted durable/wire input. No accepted
        // account name plus canonical timestamp approaches this length.
        if value.len() > 256 {
            return Err(invalid);
        }
        let mut parts = value.strip_prefix(ACCOUNT_REFERENCE_PREFIX).ok_or(invalid)?.split('/');
        let agent = parts.next().ok_or(invalid)?.parse::<AgentSoftware>().map_err(|_| invalid)?;
        let account_name = parts.next().ok_or(invalid)?.to_owned();
        let created = DateTime::parse_from_rfc3339(parts.next().ok_or(invalid)?)
            .map_err(|_| invalid)?
            .with_timezone(&Utc);
        if parts.next().is_some() {
            return Err(invalid);
        }
        crate::validation::validate_account_name(&account_name)
            .and_then(|()| crate::validation::validate_agent_type(&agent))
            .map_err(|_| invalid)?;
        let reference = Self {
            account_name,
            agent,
            created,
        };
        if reference.to_string() != value {
            return Err(invalid);
        }
        Ok(reference)
    }
}

impl TryFrom<String> for AccountCredentialReference {
    type Error = CredentialReferenceError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl From<AccountCredentialReference> for String {
    fn from(reference: AccountCredentialReference) -> Self {
        reference.to_string()
    }
}
