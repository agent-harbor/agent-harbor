// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Validation routines for account names, aliases, and agent types

use crate::{
    error::{Error, Result},
    types::{Account, AccountRegistry, AgentSoftware},
};
use regex::Regex;
use std::collections::HashSet;

/// Validate an account name
/// Account names must:
/// - Be 1-64 characters long
/// - Contain only alphanumeric characters, hyphens, and underscores
/// - Start and end with alphanumeric characters
pub fn validate_account_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(Error::InvalidAccountName(
            "Account name cannot be empty".to_string(),
        ));
    }

    if name.len() > 64 {
        return Err(Error::InvalidAccountName(
            "Account name cannot be longer than 64 characters".to_string(),
        ));
    }

    // Lazy static regex for performance - allows single hyphens/underscores but not consecutive
    static NAME_REGEX: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let regex =
        NAME_REGEX.get_or_init(|| Regex::new(r"^[a-zA-Z0-9]+(?:[-_][a-zA-Z0-9]+)*$").unwrap());

    if !regex.is_match(name) {
        return Err(Error::InvalidAccountName(
            "Account name must contain only alphanumeric characters, hyphens, and underscores, and must start and end with alphanumeric characters".to_string()
        ));
    }

    Ok(())
}

/// Validate an alias
/// Aliases have the same restrictions as account names
pub fn validate_alias(alias: &str) -> Result<()> {
    validate_account_name(alias)
}

/// Agents whose credential may be sealed as a kind-scoped vault object by
/// `ah credentials login` without a registry account: GitHub Copilot CLI,
/// whose credential is a fine-grained personal access token minted once
/// through the browser (`COPILOT_GITHUB_TOKEN`, M2). Since G9 (decision Q55)
/// the registry holds Copilot accounts as well (`ah credentials add copilot`),
/// so the entry is kept for the minted objects only.
const VAULT_OBJECT_ONLY_AGENTS: &[AgentSoftware] = &[AgentSoftware::Copilot];

/// Validate that `agent` may have a kind-scoped vault object
/// ([`crate::storage::scoped_credential_file_path`]): every agent the registry
/// can hold, plus [`VAULT_OBJECT_ONLY_AGENTS`].
pub fn validate_vault_object_agent_type(agent: &AgentSoftware) -> Result<()> {
    if VAULT_OBJECT_ONLY_AGENTS.contains(agent) {
        return Ok(());
    }
    validate_agent_type(agent)
}

/// Validate that an agent software type supports credential storage.
///
/// Not all agent software types support credential acquisition. This function
/// validates that the given agent is capable of credential storage.
pub fn validate_agent_type(agent: &AgentSoftware) -> Result<()> {
    if agent.supports_credentials() {
        Ok(())
    } else {
        Err(Error::InvalidAgentType(format!(
            "Agent '{}' does not support credential storage. Supported agents: {}",
            agent.cli_arg(),
            AgentSoftware::credential_capable_variants()
                .iter()
                .map(|a| a.cli_arg())
                .collect::<Vec<_>>()
                .join(", ")
        )))
    }
}

/// Validate an account before adding it to the registry
pub fn validate_account(account: &Account, registry: &AccountRegistry) -> Result<()> {
    // Validate account name
    validate_account_name(&account.name)?;

    // Validate agent type
    validate_agent_type(&account.agent)?;

    // Validate aliases
    for alias in &account.aliases {
        validate_alias(alias)?;
    }

    // Check for conflicts with existing accounts
    validate_no_conflicts(account, registry)?;

    Ok(())
}

/// Validate that an account doesn't conflict with existing accounts.
///
/// The new storage layout allows the same account name for different agents
/// (e.g., "blocksense" can exist for both codex and claude). Conflicts are
/// only detected when (name, agent) pairs match, or when aliases conflict
/// globally (since aliases must be unique across all accounts).
pub fn validate_no_conflicts(account: &Account, registry: &AccountRegistry) -> Result<()> {
    // Check if account (name, agent) pair conflicts
    if registry.find_account_by_name_and_agent(&account.name, &account.agent).is_some() {
        return Err(Error::AccountExists(format!(
            "{} ({})",
            account.name,
            account.agent.cli_arg()
        )));
    }

    // Check if any alias conflicts (aliases must be globally unique)
    for alias in &account.aliases {
        if registry.is_alias_taken(alias) {
            return Err(Error::DuplicateAlias(alias.clone()));
        }
    }

    Ok(())
}

/// Whether [`cleanup_stale_metadata`] drops `account` from a loaded
/// registry: an account in `error` status not used for more than 90 days.
/// A writer that edits `accounts.toml` without loading it through
/// `storage::load_registry` uses this to treat such an account as absent,
/// as every reader does.
pub fn is_stale_account(account: &crate::types::Account) -> bool {
    account.status == crate::types::AccountStatus::Error
        && (chrono::Utc::now() - account.last_used).num_days() > 90
}

/// Clean up stale metadata in the registry
/// This function identifies and removes accounts that may have become stale
/// based on various heuristics
pub fn cleanup_stale_metadata(registry: &mut AccountRegistry) -> Vec<String> {
    let mut removed_accounts = Vec::new();
    let mut to_remove = Vec::new();

    // Find accounts to remove
    for (index, account) in registry.accounts.iter().enumerate() {
        if is_stale_account(account) {
            to_remove.push(index);
            removed_accounts.push(account.name.clone());
        }
    }

    // Remove in reverse order to maintain indices
    to_remove.sort_by(|a, b| b.cmp(a));
    for index in to_remove {
        registry.accounts.remove(index);
    }

    removed_accounts
}

/// Validate the entire registry for consistency
pub fn validate_registry(registry: &AccountRegistry) -> Result<()> {
    let mut seen_identifiers = HashSet::new();

    for account in &registry.accounts {
        // Validate individual account
        validate_account_name(&account.name)?;
        validate_agent_type(&account.agent)?;

        // Check for duplicate identifiers within the registry
        for identifier in account.all_identifiers() {
            if seen_identifiers.contains(identifier) {
                return Err(Error::DuplicateAlias((*identifier).to_string()));
            }
            seen_identifiers.insert(identifier);
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Account, AccountRegistry, AgentSoftware};

    /// Verifies that valid account name patterns are accepted.
    #[test]
    fn test_validate_account_name_valid() {
        assert!(validate_account_name("valid-name").is_ok());
        assert!(validate_account_name("valid_name").is_ok());
        assert!(validate_account_name("ValidName123").is_ok());
        assert!(validate_account_name("a").is_ok());
        assert!(validate_account_name("a1").is_ok());
    }

    /// Ensures invalid account name patterns are rejected.
    #[test]
    fn test_validate_account_name_invalid() {
        assert!(validate_account_name("").is_err());
        assert!(validate_account_name("-invalid").is_err());
        assert!(validate_account_name("invalid-").is_err());
        assert!(validate_account_name("_invalid").is_err());
        assert!(validate_account_name("invalid_").is_err());
        assert!(validate_account_name("invalid name").is_err());
        assert!(validate_account_name("invalid@name").is_err());
    }

    /// Tests that (name, agent) pairs are checked for conflicts, not just names.
    /// The same account name can be used for different agents.
    #[test]
    fn test_validate_no_conflicts() {
        let mut registry = AccountRegistry::new();
        let account1 = Account::new("blocksense".to_string(), AgentSoftware::Codex);
        registry.add_account(account1);

        // Different name, different agent = OK
        let account2 = Account::new("work".to_string(), AgentSoftware::Claude);
        assert!(validate_no_conflicts(&account2, &registry).is_ok());

        // Same name, different agent = OK (new hierarchical layout allows this)
        let account3 = Account::new("blocksense".to_string(), AgentSoftware::Claude);
        assert!(validate_no_conflicts(&account3, &registry).is_ok());

        // Same name, same agent = conflict
        let account4 = Account::new("blocksense".to_string(), AgentSoftware::Codex);
        assert!(validate_no_conflicts(&account4, &registry).is_err());
    }

    #[test]
    fn test_validate_agent_type_supported() {
        for agent in AgentSoftware::credential_capable_variants() {
            assert!(
                validate_agent_type(agent).is_ok(),
                "{} should support credential storage",
                agent.cli_arg()
            );
        }
    }

    #[test]
    fn test_validate_agent_type_unsupported() {
        for agent in AgentSoftware::all().iter().filter(|agent| !agent.supports_credentials()) {
            assert!(
                validate_agent_type(agent).is_err(),
                "{} should reject credential storage",
                agent.cli_arg()
            );
        }
    }

    /// The vault-object allowlist is exactly the registry list plus Copilot: it
    /// must not become a way to seal a credential for any other agent that the
    /// registry refuses.
    #[test]
    fn vault_object_allowlist_adds_only_copilot_and_leaves_the_registry_strict() {
        for agent in AgentSoftware::credential_capable_variants() {
            assert!(validate_vault_object_agent_type(agent).is_ok(), "{agent:?}");
        }
        assert!(validate_vault_object_agent_type(&AgentSoftware::Copilot).is_ok());
        // Look-alikes and other agents the registry refuses stay refused.
        for agent in [
            AgentSoftware::CloudCopilot,
            AgentSoftware::CloudCodex,
            AgentSoftware::CloudCursor,
            AgentSoftware::CloudJules,
            AgentSoftware::Acp,
        ] {
            assert!(
                validate_vault_object_agent_type(&agent).is_err(),
                "{agent:?} must not be sealable as a vault object"
            );
        }
        // Since G9 (decision Q55) the registry holds Copilot accounts too; the
        // allowlist keeps naming Copilot for the vault objects `login
        // copilot` seals.
        assert!(validate_agent_type(&AgentSoftware::Copilot).is_ok());
        assert_eq!(VAULT_OBJECT_ONLY_AGENTS, [AgentSoftware::Copilot]);
    }
}
