// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for registry operations

use ah_credentials::{
    config::CredentialsConfig,
    registry::AccountRegistry,
    types::{Account, AgentSoftware},
};
use std::collections::HashMap;

/// Create a test credentials config for the given temp dir
fn test_config(temp_dir: &tempfile::TempDir) -> CredentialsConfig {
    CredentialsConfig {
        storage_path: Some(temp_dir.path().to_path_buf()),
        default_accounts: HashMap::new(),
        auto_verify: Default::default(),
        usage_refresh: Default::default(),
        crypto: Default::default(),
        selection_strategy: Default::default(),
        proxy_auto_switch: false,
        selection: Default::default(),
        minting: Default::default(),
        passkey: Default::default(),
        base_config_dir: None,
        ah_home_override: None,
    }
}

/// Tests complete registry lifecycle: add, find, alias, mark used, save, reload.
#[tokio::test]
async fn test_registry_full_lifecycle() {
    let log_path = ah_credentials::test_utils::setup_test_logging("test_registry_full_lifecycle");

    if let Err(e) = std::fs::write(&log_path, "Testing registry full lifecycle\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    let temp_dir = tempfile::TempDir::new().unwrap();
    let config = test_config(&temp_dir);

    let registry = AccountRegistry::new(config.clone());

    // Initially empty
    assert!(registry.is_empty().await);
    assert_eq!(registry.count().await, 0);

    // Add some accounts
    let account1 = Account::new("work-codex".to_string(), AgentSoftware::Codex);
    let account2 = Account::new("personal-claude".to_string(), AgentSoftware::Claude);
    let account3 = Account::new("team-cursor".to_string(), AgentSoftware::CursorCli);

    registry.add_account(account1.clone()).await.unwrap();
    registry.add_account(account2.clone()).await.unwrap();
    registry.add_account(account3.clone()).await.unwrap();

    assert_eq!(registry.count().await, 3);

    // Test finding accounts
    let found1 = registry.find_account("work-codex").await.unwrap();
    assert_eq!(found1.name, "work-codex");
    assert_eq!(found1.agent, AgentSoftware::Codex);

    let found2 = registry.find_account("personal-claude").await.unwrap();
    assert_eq!(found2.name, "personal-claude");
    assert_eq!(found2.agent, AgentSoftware::Claude);

    // Test accounts for agent
    let codex_accounts = registry.accounts_for_agent(&AgentSoftware::Codex).await;
    assert_eq!(codex_accounts.len(), 1);
    assert_eq!(codex_accounts[0].name, "work-codex");

    let claude_accounts = registry.accounts_for_agent(&AgentSoftware::Claude).await;
    assert_eq!(claude_accounts.len(), 1);
    assert_eq!(claude_accounts[0].name, "personal-claude");

    let cursor_accounts = registry.accounts_for_agent(&AgentSoftware::CursorCli).await;
    assert_eq!(cursor_accounts.len(), 1);
    assert_eq!(cursor_accounts[0].name, "team-cursor");

    // Test identifier availability
    assert!(registry.is_identifier_available("available-name").await);
    assert!(!registry.is_identifier_available("work-codex").await);
    assert!(!registry.is_identifier_available("personal-claude").await);

    // Test adding alias
    registry.add_alias("work-codex", "codex-work".to_string()).await.unwrap();
    let updated_account = registry.find_account("codex-work").await.unwrap();
    assert!(updated_account.has_alias("codex-work"));

    // Test marking account used
    let original_time = updated_account.last_used;
    registry.mark_account_used("work-codex").await.unwrap();
    let marked_account = registry.find_account("work-codex").await.unwrap();
    assert!(marked_account.last_used > original_time);

    // Test removing alias
    registry.remove_alias("work-codex", "codex-work").await.unwrap();
    let account_without_alias = registry.find_account("work-codex").await.unwrap();
    assert!(!account_without_alias.has_alias("codex-work"));

    // Test removing account
    let removed = registry.remove_account("personal-claude").await.unwrap();
    assert_eq!(removed.unwrap().name, "personal-claude");
    assert_eq!(registry.count().await, 2);
    assert!(registry.find_account("personal-claude").await.is_none());

    // Test save and reload
    registry.save().await.unwrap();

    // Create new registry instance and reload
    let new_registry = AccountRegistry::new(config);
    new_registry.load().await.unwrap();
    assert_eq!(new_registry.count().await, 2);

    let reloaded_codex = new_registry.find_account("work-codex").await.unwrap();
    assert_eq!(reloaded_codex.name, "work-codex");
    assert_eq!(reloaded_codex.agent, AgentSoftware::Codex);

    if let Err(e) = std::fs::write(&log_path, "Registry full lifecycle test completed\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    assert!(
        log_path.exists(),
        "Test log file should exist at: {}",
        log_path.display()
    );
}

/// Verifies registry returns appropriate errors for non-existent accounts.
#[tokio::test]
async fn test_registry_error_cases() {
    let log_path = ah_credentials::test_utils::setup_test_logging("test_registry_error_cases");

    if let Err(e) = std::fs::write(&log_path, "Testing registry error cases\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    let temp_dir = tempfile::TempDir::new().unwrap();
    let config = test_config(&temp_dir);

    let registry = AccountRegistry::new(config);

    // Try to find non-existent account
    assert!(registry.find_account("nonexistent").await.is_none());

    // Try to mark non-existent account as used
    assert!(registry.mark_account_used("nonexistent").await.is_err());

    // Try to add alias to non-existent account
    assert!(registry.add_alias("nonexistent", "alias".to_string()).await.is_err());

    // Try to remove non-existent account
    assert!(registry.remove_account("nonexistent").await.unwrap().is_none());

    // Try to remove alias from non-existent account
    assert!(registry.remove_alias("nonexistent", "alias").await.is_err());

    if let Err(e) = std::fs::write(&log_path, "Registry error cases test completed\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    assert!(
        log_path.exists(),
        "Test log file should exist at: {}",
        log_path.display()
    );
}

/// Tests finding accounts by alias and preventing duplicate aliases.
#[tokio::test]
async fn test_registry_with_aliases() {
    let log_path = ah_credentials::test_utils::setup_test_logging("test_registry_with_aliases");

    if let Err(e) = std::fs::write(&log_path, "Testing registry with aliases\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    let temp_dir = tempfile::TempDir::new().unwrap();
    let config = test_config(&temp_dir);

    let registry = AccountRegistry::new(config);

    // Create account with aliases
    let mut account = Account::new("primary".to_string(), AgentSoftware::Codex);
    account.add_alias("secondary".to_string());
    account.add_alias("tertiary".to_string());

    registry.add_account(account).await.unwrap();

    // Should be findable by name and all aliases
    assert!(registry.find_account("primary").await.is_some());
    assert!(registry.find_account("secondary").await.is_some());
    assert!(registry.find_account("tertiary").await.is_some());

    // All identifiers should be taken
    assert!(!registry.is_identifier_available("primary").await);
    assert!(!registry.is_identifier_available("secondary").await);
    assert!(!registry.is_identifier_available("tertiary").await);

    // Test that we can't add duplicate aliases
    assert!(registry.add_alias("primary", "secondary".to_string()).await.is_err());
    assert!(registry.add_alias("primary", "new-alias".to_string()).await.is_ok());

    // Verify new alias was added
    let updated = registry.find_account("new-alias").await.unwrap();
    assert!(updated.has_alias("new-alias"));

    if let Err(e) = std::fs::write(&log_path, "Registry with aliases test completed\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    assert!(
        log_path.exists(),
        "Test log file should exist at: {}",
        log_path.display()
    );
}

/// Tests retrieving default account mappings per agent type from config.
#[tokio::test]
async fn test_default_account_for_agent() {
    let log_path = ah_credentials::test_utils::setup_test_logging("test_default_account_for_agent");

    if let Err(e) = std::fs::write(&log_path, "Testing default account for agent\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    let mut default_accounts = HashMap::new();
    default_accounts.insert("codex".to_string(), "work-account".to_string());
    default_accounts.insert("claude".to_string(), "personal-account".to_string());

    let config = CredentialsConfig {
        storage_path: None,
        default_accounts,
        auto_verify: Default::default(),
        usage_refresh: Default::default(),
        crypto: Default::default(),
        selection_strategy: Default::default(),
        proxy_auto_switch: false,
        selection: Default::default(),
        minting: Default::default(),
        passkey: Default::default(),
        base_config_dir: None,
        ah_home_override: None,
    };

    let registry = AccountRegistry::new(config);

    assert_eq!(
        registry.default_account_for_agent("codex"),
        Some("work-account")
    );
    assert_eq!(
        registry.default_account_for_agent("claude"),
        Some("personal-account")
    );
    assert_eq!(registry.default_account_for_agent("cursor"), None);

    if let Err(e) = std::fs::write(&log_path, "Default account for agent test completed\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    assert!(
        log_path.exists(),
        "Test log file should exist at: {}",
        log_path.display()
    );
}

/// RLP-AREQ7, `ah credentials note`: a note is set with its time, replaced,
/// refused when invalid (the old one stays), and cleared so that neither its
/// text nor its time remains in the saved registry.
#[tokio::test]
async fn set_note_sets_replaces_refuses_and_clears_the_note() {
    let log_path = ah_credentials::test_utils::setup_test_logging(
        "set_note_sets_replaces_refuses_and_clears_the_note",
    );
    let temp_dir = tempfile::TempDir::new().unwrap();
    let registry = AccountRegistry::new(test_config(&temp_dir));
    registry
        .add_account(Account::new("work".to_string(), AgentSoftware::Claude))
        .await
        .unwrap();
    let claude = AgentSoftware::Claude;
    // What a fresh load of the saved registry holds for the account.
    let saved = || async {
        let fresh = AccountRegistry::new(test_config(&temp_dir));
        fresh.load().await.unwrap();
        let account = fresh.find_account("work").await.unwrap();
        (account.note, account.note_at_ms)
    };

    registry
        .set_note("work", &claude, Some("  unpaid invoice  "), 1_000)
        .await
        .unwrap();
    registry.save().await.unwrap();
    assert_eq!(
        saved().await,
        (Some("unpaid invoice".to_string()), Some(1_000))
    );

    registry.set_note("work", &claude, Some("paid"), 2_000).await.unwrap();
    // A refused note changes nothing.
    for bad in ["", "   ", "two\nlines", &"x".repeat(501)] {
        assert!(registry.set_note("work", &claude, Some(bad), 3_000).await.is_err());
    }
    registry.save().await.unwrap();
    assert_eq!(saved().await, (Some("paid".to_string()), Some(2_000)));

    registry.set_note("work", &claude, None, 4_000).await.unwrap();
    registry.save().await.unwrap();
    assert_eq!(
        saved().await,
        (None, None),
        "the cleared note leaves no trace"
    );
    // Clearing no note is not an error; an unknown account is.
    registry.set_note("work", &claude, None, 5_000).await.unwrap();
    assert!(registry.set_note("nobody", &claude, None, 5_000).await.is_err());
    assert!(
        std::fs::write(&log_path, "set_note lifecycle completed\n").is_ok(),
        "the test log is writable"
    );
}
