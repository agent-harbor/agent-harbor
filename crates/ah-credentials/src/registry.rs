// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! High-level account registry operations

use crate::{
    config::CredentialsConfig,
    error::{Error, Result},
    storage::{load_registry, save_registry},
    types::{Account, AccountRegistry as Registry, AgentSoftware},
    validation::{validate_account, validate_account_name},
};
use std::sync::Arc;
use tokio::sync::RwLock;

/// Thread-safe account registry manager
#[derive(Clone)]
pub struct AccountRegistry {
    config: CredentialsConfig,
    registry: Arc<RwLock<Registry>>,
}

impl AccountRegistry {
    /// Create a new registry manager
    pub fn new(config: CredentialsConfig) -> Self {
        Self {
            config,
            registry: Arc::new(RwLock::new(Registry::new())),
        }
    }

    /// Load the registry from disk
    pub async fn load(&self) -> Result<()> {
        let loaded = load_registry(&self.config).await?;
        *self.registry.write().await = loaded;
        Ok(())
    }

    /// Save the registry to disk
    pub async fn save(&self) -> Result<()> {
        let registry = self.registry.read().await;
        save_registry(&self.config, &registry).await
    }

    /// Add a new account to the registry
    pub async fn add_account(&self, account: Account) -> Result<()> {
        let mut registry = self.registry.write().await;

        // Validate the account
        validate_account(&account, &registry)?;

        // Add to registry
        registry.add_account(account);

        Ok(())
    }

    /// Remove an account from the registry by name.
    ///
    /// Note: With the new storage layout, multiple accounts can share the same name
    /// (for different agents). Use `remove_account_by_name_and_agent` for precise removal.
    pub async fn remove_account(&self, identifier: &str) -> Result<Option<Account>> {
        let mut registry = self.registry.write().await;
        Ok(registry.remove_account(identifier))
    }

    /// Remove an account by (name, agent) pair for precise removal.
    pub async fn remove_account_by_name_and_agent(
        &self,
        name: &str,
        agent: &AgentSoftware,
    ) -> Result<Option<Account>> {
        let mut registry = self.registry.write().await;
        Ok(registry.remove_account_by_name_and_agent(name, agent))
    }

    /// Find an account by name or alias.
    ///
    /// Note: With the new storage layout, if multiple accounts share the same name
    /// (for different agents), this returns the first match. Use
    /// `find_account_by_name_and_agent` for precise lookup.
    pub async fn find_account(&self, identifier: &str) -> Option<Account> {
        let registry = self.registry.read().await;
        registry.find_account(identifier).cloned()
    }

    /// Find an account by exact (name, agent) pair.
    pub async fn find_account_by_name_and_agent(
        &self,
        name: &str,
        agent: &AgentSoftware,
    ) -> Option<Account> {
        let registry = self.registry.read().await;
        registry.find_account_by_name_and_agent(name, agent).cloned()
    }

    /// Record (or, with `None`, forget) the server holding the login mailbox
    /// of the account `(name, agent)` ([`crate::Account::login_mailbox_server`];
    /// `ah credentials email-forwarding setup`). Not secret.
    pub async fn set_login_mailbox_server(
        &self,
        name: &str,
        agent: &AgentSoftware,
        server: Option<String>,
    ) -> Result<()> {
        let mut registry = self.registry.write().await;
        let account = registry
            .accounts
            .iter_mut()
            .find(|account| account.name == name && &account.agent == agent)
            .ok_or_else(|| Error::AccountNotFound(name.to_string()))?;
        account.login_mailbox_server = server;
        Ok(())
    }

    /// Set (`Some(text)`, stamped `at_ms`) or clear (`None`) the operator's
    /// note of the account `(name, agent)` (`ah credentials note`;
    /// RLP-AREQ7). The text is validated by [`crate::types::normalize_note`];
    /// a refused note changes nothing. Clearing a note that is not there is
    /// not an error.
    pub async fn set_note(
        &self,
        name: &str,
        agent: &AgentSoftware,
        note: Option<&str>,
        at_ms: i64,
    ) -> Result<()> {
        let note = note.map(crate::types::normalize_note).transpose()?;
        let mut registry = self.registry.write().await;
        let account = registry
            .accounts
            .iter_mut()
            .find(|account| account.name == name && &account.agent == agent)
            .ok_or_else(|| Error::AccountNotFound(name.to_string()))?;
        account.note_at_ms = note.as_ref().map(|_| at_ms);
        account.note = note;
        Ok(())
    }

    /// Update an account's last used timestamp
    pub async fn mark_account_used(&self, identifier: &str) -> Result<()> {
        let mut registry = self.registry.write().await;

        if let Some(account) = registry.find_account_mut(identifier) {
            account.mark_used();
            Ok(())
        } else {
            Err(Error::AccountNotFound(identifier.to_string()))
        }
    }

    /// Update one account's telemetry in place. The Codex refresh uses this to record
    /// the plan from a freshly read id token (MAS-AREQ6).
    pub async fn update_telemetry<F>(&self, identifier: &str, update: F) -> Result<()>
    where
        F: FnOnce(&mut crate::types::HealthTelemetry),
    {
        let mut registry = self.registry.write().await;
        match registry.find_account_mut(identifier) {
            Some(account) => {
                update(&mut account.telemetry);
                Ok(())
            }
            None => Err(Error::AccountNotFound(identifier.to_string())),
        }
    }

    /// Add an alias to an account
    pub async fn add_alias(&self, account_name: &str, alias: String) -> Result<()> {
        validate_account_name(&alias)?;

        let mut registry = self.registry.write().await;

        // Check if alias is taken first (before borrowing mutably)
        if registry.is_identifier_taken(&alias) {
            return Err(Error::DuplicateAlias(alias));
        }

        if let Some(account) = registry.find_account_mut(account_name) {
            account.add_alias(alias);
            Ok(())
        } else {
            Err(Error::AccountNotFound(account_name.to_string()))
        }
    }

    /// Remove an alias from an account
    pub async fn remove_alias(&self, account_name: &str, alias: &str) -> Result<()> {
        let mut registry = self.registry.write().await;

        if let Some(account) = registry.find_account_mut(account_name) {
            account.remove_alias(alias);
            Ok(())
        } else {
            Err(Error::AccountNotFound(account_name.to_string()))
        }
    }

    /// Get all accounts for a specific agent software type
    pub async fn accounts_for_agent(&self, agent: &AgentSoftware) -> Vec<Account> {
        let registry = self.registry.read().await;
        registry.accounts_for_agent(agent).into_iter().cloned().collect()
    }

    /// Get active accounts for a specific agent software type.
    ///
    /// Returns only accounts with `AccountStatus::Active`, sorted by `last_used`
    /// (most recently used first) for consistent ordering.
    ///
    /// This method is designed for credential selection strategies (M9):
    /// - Round-robin: cycle through returned accounts in order
    /// - Highest-limit: compare telemetry data across returned accounts
    pub async fn active_accounts_for_agent(&self, agent: &AgentSoftware) -> Vec<Account> {
        let registry = self.registry.read().await;
        registry.active_accounts_for_agent(agent).into_iter().cloned().collect()
    }

    /// Get all accounts
    pub async fn all_accounts(&self) -> Vec<Account> {
        let registry = self.registry.read().await;
        registry.accounts.clone()
    }

    /// Check if an identifier is available.
    ///
    /// Note: With the new storage layout, this checks if the identifier is used
    /// as a name OR alias by ANY account. Account names can be shared across
    /// different agents, so use `is_name_available_for_agent` for precise checks.
    pub async fn is_identifier_available(&self, identifier: &str) -> bool {
        let registry = self.registry.read().await;
        !registry.is_identifier_taken(identifier)
    }

    /// Check if a (name, agent) pair is available for a new account.
    pub async fn is_name_available_for_agent(&self, name: &str, agent: &AgentSoftware) -> bool {
        let registry = self.registry.read().await;
        registry.find_account_by_name_and_agent(name, agent).is_none()
    }

    /// Check if an alias is already taken (ignores account names).
    pub async fn is_alias_taken(&self, alias: &str) -> bool {
        let registry = self.registry.read().await;
        registry.is_alias_taken(alias)
    }

    /// Get the number of accounts
    pub async fn count(&self) -> usize {
        let registry = self.registry.read().await;
        registry.len()
    }

    /// Check if the registry is empty
    pub async fn is_empty(&self) -> bool {
        let registry = self.registry.read().await;
        registry.is_empty()
    }

    /// Get the default account for an agent type
    pub fn default_account_for_agent(&self, agent: &str) -> Option<&str> {
        self.config.default_account_for_agent(agent)
    }

    /// Reload the registry from disk
    pub async fn reload(&self) -> Result<()> {
        self.load().await
    }
}
