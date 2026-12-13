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
        return Err(account_exists(account));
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

/// The [`Error::AccountExists`] of `account`'s (name, agent) pair.
fn account_exists(account: &Account) -> Error {
    Error::AccountExists(format!("{} ({})", account.name, account.agent.cli_arg()))
}

/// Validate the entire registry for consistency: every account's name and
/// agent, and the uniqueness the registry promises
/// (`specs/Credentials-Management.md` § Account Metadata).
///
/// * An account is its (name, agent) pair: "Account uniqueness is determined
///   by the (name, agent) pair, allowing the same name to be reused across
///   different agents". One name serving several agents is what storage holds
///   (`keys/<name>/<agent>.json`, one file per agent) and what adding an
///   account admits ([`validate_no_conflicts`]), so it is valid here too; only
///   the same pair twice is a conflict ([`Error::AccountExists`]).
/// * An alias names one account: "Aliases must be globally unique across all
///   accounts (unlike names which can be shared across agents)". No two
///   accounts carry the same alias, and an alias is no other account's name
///   ([`Error::DuplicateAlias`]). An alias equal to its own account's name,
///   or listed twice on one account, adds nothing and is allowed.
pub fn validate_registry(registry: &AccountRegistry) -> Result<()> {
    let names: HashSet<&str> =
        registry.accounts.iter().map(|account| account.name.as_str()).collect();
    let mut accounts: HashSet<(&str, AgentSoftware)> = HashSet::new();
    let mut aliases: HashSet<&str> = HashSet::new();

    for account in &registry.accounts {
        // Validate individual account
        validate_account_name(&account.name)?;
        validate_agent_type(&account.agent)?;

        if !accounts.insert((account.name.as_str(), account.agent)) {
            return Err(account_exists(account));
        }

        let mut own_aliases: HashSet<&str> = HashSet::new();
        for alias in &account.aliases {
            if *alias == account.name || !own_aliases.insert(alias.as_str()) {
                continue;
            }
            if names.contains(alias.as_str()) || !aliases.insert(alias.as_str()) {
                return Err(Error::DuplicateAlias(alias.clone()));
            }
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

    /// Three agents that can hold credentials, for registries in which one
    /// name serves several of them.
    fn three_agents() -> [AgentSoftware; 3] {
        let agents = AgentSoftware::credential_capable_variants();
        [agents[0], agents[1], agents[2]]
    }

    /// One account name may serve several agents: "Account uniqueness is
    /// determined by the (name, agent) pair" (`specs/Credentials-Management.md`
    /// § Account Metadata). Adding such accounts one by one admits them, and
    /// storage saves and loads the registry they make (credentials side by
    /// side at `keys/<name>/<agent>.json`), so that registry is valid.
    #[test]
    fn a_registry_may_use_one_account_name_for_several_agents() {
        let log = crate::test_utils::TestLog::new("validate_registry_shared_name");
        let [first, second, third] = three_agents();
        let mut registry = AccountRegistry::new();
        for (name, agent) in [
            ("work", first),
            ("work", second),
            ("blocksense", first),
            ("blocksense", second),
            ("blocksense", third),
        ] {
            let account = Account::new(name.to_string(), agent);
            validate_account(&account, &registry)
                .unwrap_or_else(|error| panic!("adding {name} ({agent:?}): {error}"));
            registry.add_account(account);
        }

        let storage = tempfile::TempDir::new().expect("create credentials storage directory");
        let config = crate::config::CredentialsConfig {
            storage_path: Some(storage.path().to_path_buf()),
            ..Default::default()
        };
        let loaded = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build a runtime")
            .block_on(async {
                crate::storage::save_registry(&config, &registry).await?;
                crate::storage::load_registry(&config).await
            })
            .expect("storage saves and loads one name serving several agents");
        assert_eq!(loaded.accounts.len(), 5, "{loaded:?}");

        for (which, registry) in [("as added", &registry), ("as loaded", &loaded)] {
            let outcome = validate_registry(registry);
            log.append(format!(
                "five accounts under two names, {which}: {outcome:?}"
            ));
            assert!(
                outcome.is_ok(),
                "a name shared across agents is valid {which}: {outcome:?}"
            );
        }
    }

    /// What stays refused: the same (name, agent) pair twice, an alias two
    /// accounts carry, and an alias that is another account's name. An alias
    /// equal to its own account's name is allowed, even when another agent's
    /// account shares that name.
    #[test]
    fn a_registry_refuses_a_repeated_account_and_an_ambiguous_alias() {
        let log = crate::test_utils::TestLog::new("validate_registry_conflicts");
        let [first, second, _] = three_agents();
        let registry_of = |accounts: Vec<Account>| {
            let mut registry = AccountRegistry::new();
            for account in accounts {
                registry.add_account(account);
            }
            registry
        };
        let with_alias = |name: &str, agent: AgentSoftware, alias: &str| {
            let mut account = Account::new(name.to_string(), agent);
            account.add_alias(alias.to_string());
            account
        };

        let twice = registry_of(vec![
            Account::new("work".to_string(), first),
            Account::new("work".to_string(), second),
            Account::new("work".to_string(), first),
        ]);
        let outcome = validate_registry(&twice);
        log.append(format!("the same pair twice: {outcome:?}"));
        assert!(
            matches!(&outcome, Err(Error::AccountExists(label)) if *label == format!("work ({})", first.cli_arg())),
            "{outcome:?}"
        );

        let shared_alias = registry_of(vec![
            with_alias("work", first, "w"),
            with_alias("work", second, "w"),
        ]);
        let outcome = validate_registry(&shared_alias);
        log.append(format!("one alias on two accounts: {outcome:?}"));
        assert!(
            matches!(&outcome, Err(Error::DuplicateAlias(alias)) if alias == "w"),
            "{outcome:?}"
        );

        let alias_is_a_name = registry_of(vec![
            Account::new("personal".to_string(), first),
            with_alias("work", second, "personal"),
        ]);
        let outcome = validate_registry(&alias_is_a_name);
        log.append(format!(
            "an alias that is another account's name: {outcome:?}"
        ));
        assert!(
            matches!(&outcome, Err(Error::DuplicateAlias(alias)) if alias == "personal"),
            "{outcome:?}"
        );

        let own_name = registry_of(vec![
            with_alias("work", first, "work"),
            Account::new("work".to_string(), second),
        ]);
        let outcome = validate_registry(&own_name);
        log.append(format!(
            "an alias equal to its own shared name: {outcome:?}"
        ));
        assert!(outcome.is_ok(), "{outcome:?}");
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
