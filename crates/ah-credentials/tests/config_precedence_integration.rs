// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for config precedence and AH_HOME override

use ah_credentials::config::CredentialsConfig;
use config_core::{load_all, paths::Paths};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use tempfile::TempDir;

/// Merge the layers of `paths` through `load_all`, failing on a layer that did
/// not load.
///
/// `load_all` drops an invalid layer and records why in `layer_errors`, so
/// without this check a layer the schema rejects reads as one that set nothing
/// and the test fails, if at all, with `missing path: credentials` instead of
/// the key the schema refused.
fn load_layers(paths: &Paths) -> config_core::Resolved {
    let resolved = load_all(paths, None).unwrap();
    assert!(
        resolved.layer_errors.is_empty(),
        "a configuration layer did not load: {:?}",
        resolved.layer_errors
    );
    resolved
}

/// Every key `CredentialsConfig` reads is one the configuration schema
/// accepts.
///
/// `[credentials]` in config-core's schema rejects unknown keys and a rejected
/// key fails its whole layer, so a field added to `CredentialsConfig` without
/// its schema counterpart is a setting no configuration file can carry. The
/// config is filled with a non-default value in every field, serialized the way
/// it reads, and validated against the schema as a layer would be.
#[test]
fn every_credentials_key_the_reader_honours_passes_the_schema() {
    let config = CredentialsConfig {
        storage_path: Some("/custom/credentials".into()),
        default_accounts: HashMap::from([("codex".to_string(), "work".to_string())]),
        auto_verify: ah_credentials::config::AutoVerifyConfig {
            on_start: true,
            interval: Some(3600),
        },
        usage_refresh: ah_credentials::UsageRefreshConfig {
            enabled: true,
            interval_seconds: 600,
        },
        crypto: ah_credentials::config::CryptoTunables {
            memory_kib: 1024,
            iterations: 2,
            parallelism: 2,
            cache_ttl_secs: 60,
        },
        selection_strategy: ah_credentials::SelectionStrategy::Balanced,
        proxy_auto_switch: true,
        selection: Default::default(),
        minting: ah_credentials::vault_account::MintingConfig {
            on_demand_accounts: vec!["claude:work".to_string()],
        },
        passkey: ah_credentials::config::PasskeySettings {
            passkey_import: ah_credentials::config::PasskeyImportSettings { enabled: true },
            passkey_unattended: [("chatgpt".to_string(), true)].into_iter().collect(),
            floor_notices: Vec::new(),
        },
        base_config_dir: None,
        ah_home_override: None,
    };
    let layer = serde_json::json!({ "credentials": serde_json::to_value(&config).unwrap() });
    let faults = config_core::loader::schema_faults(&layer);
    assert!(
        faults.is_empty(),
        "the schema rejects keys CredentialsConfig reads: {faults:?}"
    );
}

/// ASTR-AREQ1: `auto` is accepted wherever a strategy name is, as the alias of
/// `balanced`, so a configuration file that says `selection-strategy = "auto"`
/// passes the schema (which rejects a misspelling) and reads as `balanced`.
#[test]
fn selection_strategy_auto_is_accepted_by_the_schema_as_the_alias_of_balanced() {
    for accepted in [
        "balanced",
        "auto",
        "default",
        "round-robin",
        "highest-limit",
    ] {
        let layer = serde_json::json!({ "credentials": { "selection-strategy": accepted } });
        let faults = config_core::loader::schema_faults(&layer);
        assert!(
            faults.is_empty(),
            "the schema rejects selection-strategy = {accepted:?}: {faults:?}"
        );
    }
    let misspelt = serde_json::json!({ "credentials": { "selection-strategy": "fastest" } });
    assert!(
        !config_core::loader::schema_faults(&misspelt).is_empty(),
        "a misspelling must still fail the layer"
    );
    let parsed: ah_credentials::SelectionStrategy =
        serde_json::from_value(serde_json::json!("auto")).expect("auto reads");
    assert_eq!(parsed, ah_credentials::SelectionStrategy::Balanced);
}

/// Tests extracting credentials config from merged config-core JSON.
#[tokio::test]
async fn test_credentials_config_extraction_from_merged_config() {
    let log_path = ah_credentials::test_utils::setup_test_logging(
        "test_credentials_config_extraction_from_merged_config",
    );

    if let Err(e) = std::fs::write(
        &log_path,
        "Testing credentials config extraction from merged config\n",
    ) {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }
    let temp_dir = TempDir::new().unwrap();

    // Create a user config with credentials settings
    let user_config_path = temp_dir.path().join("user_config.toml");
    fs::write(
        &user_config_path,
        r#"
        [credentials]
        storage-path = "/custom/credentials/path"
        default-accounts = { codex = "work", claude = "personal" }

        [credentials.auto-verify]
        on-start = true
        interval = 3600
        "#,
    )
    .unwrap();

    // Create paths for config loading
    let paths = Paths {
        system: temp_dir.path().join("system.toml"),
        user: user_config_path,
        repo: None,
        repo_user: None,
        cli_config: None,
    };

    // Load and merge configuration
    let resolved = load_layers(&paths);

    // Extract credentials config from merged JSON using from_resolved_config
    // This demonstrates the real integration path where base_config_dir is set
    let credentials_config = CredentialsConfig::from_resolved_config(
        &resolved.json,
        &resolved.provenance,
        temp_dir.path().to_path_buf(),
    )
    .unwrap();

    // Verify the config was extracted correctly
    assert_eq!(
        credentials_config.storage_path,
        Some("/custom/credentials/path".into())
    );
    assert_eq!(
        credentials_config.default_accounts.get("codex"),
        Some(&"work".to_string())
    );
    assert_eq!(
        credentials_config.default_accounts.get("claude"),
        Some(&"personal".to_string())
    );
    assert!(credentials_config.auto_verify.on_start);
    assert_eq!(credentials_config.auto_verify.interval, Some(3600));

    if let Err(e) = std::fs::write(&log_path, "Config extraction test completed successfully\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    assert!(
        log_path.exists(),
        "Test log file should exist at: {}",
        log_path.display()
    );
}

/// Verifies user config values override system config values.
#[tokio::test]
async fn test_config_precedence_user_over_system() {
    let log_path =
        ah_credentials::test_utils::setup_test_logging("test_config_precedence_user_over_system");

    if let Err(e) = std::fs::write(&log_path, "Testing config precedence: user over system\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    let temp_dir = TempDir::new().unwrap();

    // Create system config
    let system_config_path = temp_dir.path().join("system_config.toml");
    fs::write(
        &system_config_path,
        r#"
        [credentials]
        storage-path = "/system/path"
        default-accounts = { codex = "system-default" }
        "#,
    )
    .unwrap();

    // Create user config that overrides
    let user_config_path = temp_dir.path().join("user_config.toml");
    fs::write(
        &user_config_path,
        r#"
        [credentials]
        storage-path = "/user/path"
        default-accounts = { codex = "user-default", claude = "user-claude" }
        "#,
    )
    .unwrap();

    let paths = Paths {
        system: system_config_path,
        user: user_config_path,
        repo: None,
        repo_user: None,
        cli_config: None,
    };

    let resolved = load_layers(&paths);
    let credentials_config: CredentialsConfig =
        config_core::extract::get_at(&resolved.json, "credentials").unwrap();

    // User config should override system config
    assert_eq!(credentials_config.storage_path, Some("/user/path".into()));
    assert_eq!(
        credentials_config.default_accounts.get("codex"),
        Some(&"user-default".to_string())
    );
    assert_eq!(
        credentials_config.default_accounts.get("claude"),
        Some(&"user-claude".to_string())
    );

    if let Err(e) = std::fs::write(&log_path, "User over system precedence test completed\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    assert!(
        log_path.exists(),
        "Test log file should exist at: {}",
        log_path.display()
    );
}

/// Verifies repo-level config values override user config values.
#[tokio::test]
async fn test_config_precedence_repo_over_user() {
    let log_path =
        ah_credentials::test_utils::setup_test_logging("test_config_precedence_repo_over_user");

    if let Err(e) = std::fs::write(&log_path, "Testing config precedence: repo over user\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    let temp_dir = TempDir::new().unwrap();
    let repo_root = temp_dir.path().join("repo");
    fs::create_dir(&repo_root).unwrap();

    // Create user config
    let user_config_path = temp_dir.path().join("user_config.toml");
    fs::write(
        &user_config_path,
        r#"
        [credentials]
        storage-path = "/user/path"
        "#,
    )
    .unwrap();

    // Create repo config that should override user
    let repo_config_path = repo_root.join(".agents").join("config.toml");
    fs::create_dir_all(repo_config_path.parent().unwrap()).unwrap();
    fs::write(
        &repo_config_path,
        r#"
        [credentials]
        storage-path = "/repo/path"
        "#,
    )
    .unwrap();

    let paths = Paths {
        system: temp_dir.path().join("system.toml"),
        user: user_config_path,
        repo: Some(repo_config_path),
        repo_user: None,
        cli_config: None,
    };

    let resolved = load_layers(&paths);
    let credentials_config: CredentialsConfig =
        config_core::extract::get_at(&resolved.json, "credentials").unwrap();

    // Repo config should override user config
    assert_eq!(credentials_config.storage_path, Some("/repo/path".into()));

    if let Err(e) = std::fs::write(&log_path, "Repo over user precedence test completed\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    assert!(
        log_path.exists(),
        "Test log file should exist at: {}",
        log_path.display()
    );
}

/// Tests that ah_home_override determines storage directory location.
#[tokio::test]
async fn test_ah_home_environment_override() {
    let log_path =
        ah_credentials::test_utils::setup_test_logging("test_ah_home_environment_override");

    if let Err(e) = std::fs::write(&log_path, "Testing AH_HOME environment override\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    let temp_dir = TempDir::new().unwrap();
    let ah_home = temp_dir.path().join("ah-home");

    let config = CredentialsConfig {
        storage_path: None, // No custom storage path set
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
        ah_home_override: Some(ah_home.clone()),
    };

    // The storage_dir method should use ah_home_override
    let storage_dir = config.storage_dir().unwrap();
    assert_eq!(storage_dir, ah_home.join("credentials"));

    if let Err(e) = std::fs::write(&log_path, "AH_HOME environment override test completed\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    assert!(
        log_path.exists(),
        "Test log file should exist at: {}",
        log_path.display()
    );
}

/// Verifies explicit storage_path takes precedence over AH_HOME.
#[tokio::test]
async fn test_ah_home_custom_storage_path_precedence() {
    let log_path = ah_credentials::test_utils::setup_test_logging(
        "test_ah_home_custom_storage_path_precedence",
    );

    if let Err(e) = std::fs::write(
        &log_path,
        "Testing custom storage path precedence over AH_HOME\n",
    ) {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    let temp_dir = TempDir::new().unwrap();
    let ah_home = temp_dir.path().join("ah-home");

    let config = CredentialsConfig {
        storage_path: Some("/explicit/custom/path".into()), // Explicit storage path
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
        ah_home_override: Some(ah_home.clone()),
    };

    // Explicit storage_path should take precedence over AH_HOME override
    let storage_dir = config.storage_dir().unwrap();
    assert_eq!(storage_dir, PathBuf::from("/explicit/custom/path"));

    if let Err(e) = std::fs::write(&log_path, "Custom storage path precedence test completed\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    assert!(
        log_path.exists(),
        "Test log file should exist at: {}",
        log_path.display()
    );
}

/// Tests JSON serialization and deserialization of CredentialsConfig.
#[tokio::test]
async fn test_credentials_config_serialization() {
    let log_path =
        ah_credentials::test_utils::setup_test_logging("test_credentials_config_serialization");

    if let Err(e) = std::fs::write(&log_path, "Testing credentials config serialization\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    let mut default_accounts = HashMap::new();
    default_accounts.insert("codex".to_string(), "work-account".to_string());
    default_accounts.insert("claude".to_string(), "personal-account".to_string());

    let config = CredentialsConfig {
        storage_path: Some("/test/path".into()),
        default_accounts,
        auto_verify: ah_credentials::config::AutoVerifyConfig {
            on_start: true,
            interval: Some(7200),
        },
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

    // Serialize to JSON
    let json = serde_json::to_value(&config).unwrap();

    // Verify structure
    assert_eq!(json["storage-path"], "/test/path");
    assert_eq!(json["default-accounts"]["codex"], "work-account");
    assert_eq!(json["default-accounts"]["claude"], "personal-account");
    assert_eq!(json["auto-verify"]["on-start"], true);
    assert_eq!(json["auto-verify"]["interval"], 7200);

    // Deserialize back
    let deserialized: CredentialsConfig = serde_json::from_value(json).unwrap();
    assert_eq!(deserialized.storage_path, Some("/test/path".into()));
    assert!(deserialized.auto_verify.on_start);
    assert_eq!(deserialized.auto_verify.interval, Some(7200));

    if let Err(e) = std::fs::write(&log_path, "Config serialization test completed\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    assert!(
        log_path.exists(),
        "Test log file should exist at: {}",
        log_path.display()
    );
}

/// Verifies CredentialsConfig::default() has expected empty/disabled values.
#[tokio::test]
async fn test_credentials_config_default_values() {
    let log_path =
        ah_credentials::test_utils::setup_test_logging("test_credentials_config_default_values");

    if let Err(e) = std::fs::write(&log_path, "Testing credentials config default values\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    let config = CredentialsConfig::default();

    assert!(config.storage_path.is_none());
    assert!(config.default_accounts.is_empty());
    assert!(!config.auto_verify.on_start);
    assert!(config.auto_verify.interval.is_none());

    if let Err(e) = std::fs::write(&log_path, "Config default values test completed\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    assert!(
        log_path.exists(),
        "Test log file should exist at: {}",
        log_path.display()
    );
}

/// Tests full config precedence chain: storage_path > AH_HOME > base_config_dir.
#[tokio::test]
async fn test_full_config_precedence_system_user_repo_ah_home() {
    let log_path = ah_credentials::test_utils::setup_test_logging(
        "test_full_config_precedence_system_user_repo_ah_home",
    );

    if let Err(e) = std::fs::write(
        &log_path,
        "Testing full config precedence with system/user/repo layering + AH_HOME\n",
    ) {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    let temp_dir = TempDir::new().unwrap();

    // Create system config (lowest precedence for base_config_dir)
    let system_config_path = temp_dir.path().join("system.toml");
    fs::write(
        &system_config_path,
        r#"
        [credentials]
        default-accounts = { codex = "system-default" }
        "#,
    )
    .unwrap();

    // Create user config (overrides system)
    let user_config_path = temp_dir.path().join("user.toml");
    fs::write(
        &user_config_path,
        r#"
        [credentials]
        default-accounts = { codex = "user-default" }
        "#,
    )
    .unwrap();

    // Create repo config (overrides user)
    let repo_config_path = temp_dir.path().join("repo.toml");
    fs::write(
        &repo_config_path,
        r#"
        [credentials]
        default-accounts = { codex = "repo-default" }
        "#,
    )
    .unwrap();

    // Set AH_HOME environment variable (should override base_config_dir)
    let ah_home_dir = temp_dir.path().join("ah-home");
    std::env::set_var("AH_HOME", ah_home_dir.to_string_lossy().to_string());

    // Create paths for config loading - note base_config_dir will be set to temp_dir
    let paths = Paths {
        system: system_config_path,
        user: user_config_path,
        repo: Some(repo_config_path),
        repo_user: None,
        cli_config: None,
    };

    // Load and merge configuration
    let resolved = load_layers(&paths);

    // Extract credentials config using from_resolved_config (real integration path)
    let credentials_config = CredentialsConfig::from_resolved_config(
        &resolved.json,
        &resolved.provenance,
        temp_dir.path().to_path_buf(),
    )
    .unwrap();

    if let Err(e) = std::fs::write(
        &log_path,
        format!(
            "Resolved config storage_path: {:?}, base_config_dir: {:?}\n",
            credentials_config.storage_path, credentials_config.base_config_dir
        ),
    ) {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    // The repo layer's default account overrides the user's and the system's.
    assert_eq!(
        credentials_config.default_account_for_agent("codex"),
        Some("repo-default")
    );

    // Verify precedence: AH_HOME should win over base_config_dir (which contains repo/user/system configs)
    let storage_dir = credentials_config.storage_dir().unwrap();
    assert_eq!(
        storage_dir,
        ah_home_dir.join("credentials"),
        "AH_HOME should take precedence over base_config_dir"
    );

    // Now test that storage_path wins over AH_HOME
    let config_with_explicit_path = CredentialsConfig {
        storage_path: Some("/explicit/custom/path".into()),
        default_accounts: HashMap::new(),
        auto_verify: Default::default(),
        usage_refresh: Default::default(),
        crypto: Default::default(),
        selection_strategy: Default::default(),
        proxy_auto_switch: false,
        selection: Default::default(),
        minting: Default::default(),
        passkey: Default::default(),
        base_config_dir: credentials_config.base_config_dir,
        ah_home_override: None,
    };

    let storage_dir_explicit = config_with_explicit_path.storage_dir().unwrap();
    assert_eq!(
        storage_dir_explicit,
        PathBuf::from("/explicit/custom/path"),
        "Explicit storage_path should take precedence over AH_HOME"
    );

    if let Err(e) = std::fs::write(&log_path, "Config precedence test completed successfully\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    // Clean up
    std::env::remove_var("AH_HOME");
    assert!(
        log_path.exists(),
        "Test log file should exist at: {}",
        log_path.display()
    );
}

/// `MAS-AREQ7`: `[credentials.selection.overdue-boost]` passes the
/// configuration schema in the spellings the operator writes it, and the
/// schema (not only the reader) refuses an unknown key, a malformed duration
/// and a non-positive scale, each naming the key.
#[test]
fn the_overdue_boost_table_is_in_the_configuration_schema() {
    let accepted = serde_json::json!({ "credentials": { "selection": {
        "max-concurrent-per-account": 2,
        "overdue-boost": {
            "agents": { "claude": { "target": "3d", "time-constant": "12h", "scale": 4000 } },
            "accounts": { "claude:work": { "target": "1d12h" } }
        }
    } } });
    let faults = config_core::loader::schema_faults(&accepted);
    assert!(
        faults.is_empty(),
        "the schema rejects the overdue-boost table: {faults:?}"
    );

    for (what, layer) in [
        (
            "an unknown key",
            serde_json::json!({ "credentials": { "selection": { "overdue-boost": {
                "agents": { "claude": { "tau": "1d" } } } } } }),
        ),
        (
            "a malformed duration",
            serde_json::json!({ "credentials": { "selection": { "overdue-boost": {
                "agents": { "claude": { "target": "two days" } } } } } }),
        ),
        (
            "a zero scale",
            serde_json::json!({ "credentials": { "selection": { "overdue-boost": {
                "agents": { "claude": { "scale": 0 } } } } } }),
        ),
        (
            "a negative scale",
            serde_json::json!({ "credentials": { "selection": { "overdue-boost": {
                "agents": { "claude": { "scale": -3 } } } } } }),
        ),
        (
            "a per-account time constant",
            serde_json::json!({ "credentials": { "selection": { "overdue-boost": {
                "accounts": { "claude:work": { "time-constant": "1d" } } } } } }),
        ),
    ] {
        assert!(
            !config_core::loader::schema_faults(&layer).is_empty(),
            "the schema must refuse {what}"
        );
    }
}

/// The 2026-11-16 decision on
/// `issues/2026-10-27-repository-configuration-can-redirect-the-credential-registry-and-weaken-its-encryption.org`:
/// a repository's in-tree configuration (an untrusted scope) cannot redirect
/// the credentials registry, opt accounts in to unattended minting, or lower
/// the Argon2id cost. Trusted values stand; a raise from the repository is
/// honoured; ordinary preferences keep their precedence.
#[test]
fn an_untrusted_repository_scope_cannot_redirect_or_weaken_the_registry() {
    let temp_dir = TempDir::new().unwrap();
    let user_config_path = temp_dir.path().join("user.toml");
    fs::write(
        &user_config_path,
        r#"
        [credentials]
        storage-path = "/trusted/credentials"
        default-accounts = { codex = "user-default" }

        [credentials.minting]
        on-demand-accounts = ["claude:work"]

        [credentials.crypto]
        memory-kib = 131072
        iterations = 4
        "#,
    )
    .unwrap();
    let repo_config_path = temp_dir.path().join("repo.toml");
    fs::write(
        &repo_config_path,
        r#"
        [credentials]
        storage-path = "/planted/by/the/repository"
        default-accounts = { codex = "repo-default" }

        [credentials.minting]
        on-demand-accounts = ["claude:work", "codex:attacker"]

        [credentials.crypto]
        memory-kib = 8
        iterations = 1
        parallelism = 4
        "#,
    )
    .unwrap();
    let paths = Paths {
        system: temp_dir.path().join("system.toml"),
        user: user_config_path,
        repo: Some(repo_config_path),
        repo_user: None,
        cli_config: None,
    };
    let resolved = load_layers(&paths);
    let config = CredentialsConfig::from_resolved_config(
        &resolved.json,
        &resolved.provenance,
        temp_dir.path().to_path_buf(),
    )
    .unwrap();

    // Trusted scopes only: the user's values stand.
    assert_eq!(
        config.storage_path,
        Some(PathBuf::from("/trusted/credentials"))
    );
    assert_eq!(
        config.minting.on_demand_accounts,
        vec!["claude:work".to_string()]
    );
    // Raise only: the repository's lower costs are clamped to the trusted ones,
    // its higher parallelism is honoured.
    assert_eq!(config.crypto.memory_kib, 131072);
    assert_eq!(config.crypto.iterations, 4);
    assert_eq!(config.crypto.parallelism, 4);
    // An ordinary preference keeps its precedence: the repository wins.
    assert_eq!(
        config.default_account_for_agent("codex"),
        Some("repo-default")
    );
}

/// With no trusted value, a repository's `storage-path` and minting list are
/// ignored outright and its lower Argon2id cost is clamped to the default.
#[test]
fn an_untrusted_value_with_no_trusted_one_falls_back_to_the_default() {
    let temp_dir = TempDir::new().unwrap();
    let repo_config_path = temp_dir.path().join("repo.toml");
    fs::write(
        &repo_config_path,
        r#"
        [credentials]
        storage-path = "/planted/by/the/repository"

        [credentials.minting]
        on-demand-accounts = ["codex:attacker"]

        [credentials.crypto]
        memory-kib = 8
        iterations = 1
        "#,
    )
    .unwrap();
    let paths = Paths {
        system: temp_dir.path().join("system.toml"),
        user: temp_dir.path().join("user.toml"),
        repo: Some(repo_config_path),
        repo_user: None,
        cli_config: None,
    };
    let resolved = load_layers(&paths);
    let config = CredentialsConfig::from_resolved_config(
        &resolved.json,
        &resolved.provenance,
        temp_dir.path().to_path_buf(),
    )
    .unwrap();

    assert_eq!(config.storage_path, None);
    assert!(config.minting.on_demand_accounts.is_empty());
    assert_eq!(
        config.crypto.memory_kib,
        ah_credentials::crypto::DEFAULT_MEMORY_KIB
    );
    assert_eq!(
        config.crypto.iterations,
        ah_credentials::crypto::DEFAULT_ITERATIONS
    );
    assert_eq!(
        config.crypto.parallelism,
        ah_credentials::crypto::DEFAULT_PARALLELISM
    );
}

/// PCI-M1 (`specs/Passkey-Credential-Importer.md` § Policy, "Enabling"): a
/// repository configuration that enables the passkey importer and unattended
/// sign-in enables neither for a user whose own configuration does not; each
/// ignored key is reported naming the key and the layer. The user's own
/// layer enables exactly the provider it names.
#[test]
fn pci_passkey_keys_honoured_only_from_trusted_layers() {
    let temp_dir = TempDir::new().unwrap();
    let repo_config_path = temp_dir.path().join("repo.toml");
    fs::write(
        &repo_config_path,
        r#"
        [credentials.passkey-import]
        enabled = true

        [credentials.passkey-unattended]
        chatgpt = true
        claude = true
        "#,
    )
    .unwrap();
    let user_config_path = temp_dir.path().join("user.toml");
    let paths = |user: PathBuf| Paths {
        system: temp_dir.path().join("system.toml"),
        user,
        repo: Some(repo_config_path.clone()),
        repo_user: None,
        cli_config: None,
    };
    let read = |paths: &Paths| {
        let resolved = load_layers(paths);
        CredentialsConfig::from_resolved_config(
            &resolved.json,
            &resolved.provenance,
            temp_dir.path().to_path_buf(),
        )
        .unwrap()
    };

    // The user's file does not exist: only the repository asks.
    let config = read(&paths(user_config_path.clone()));
    let policy = config.passkey_policy();
    assert!(!policy.import_enabled, "a repository enabled the importer");
    assert!(!policy.unattended_enabled("chatgpt"));
    assert!(!policy.unattended_enabled("claude"));
    let notices = &config.passkey.floor_notices;
    assert_eq!(notices.len(), 3, "{notices:?}");
    for key in [
        "credentials.passkey-import.enabled",
        "credentials.passkey-unattended.chatgpt",
        "credentials.passkey-unattended.claude",
    ] {
        assert!(
            notices.iter().any(|n| n.contains(key) && n.contains("repo")),
            "no notice names {key} and the repo layer: {notices:?}"
        );
    }

    // The user's own layer enables the importer and chatgpt only; the
    // repository's `claude = true` is still ignored.
    fs::write(
        &user_config_path,
        r#"
        [credentials.passkey-import]
        enabled = true

        [credentials.passkey-unattended]
        chatgpt = true
        "#,
    )
    .unwrap();
    let config = read(&paths(user_config_path.clone()));
    let policy = config.passkey_policy();
    assert!(policy.import_enabled);
    assert!(policy.unattended_enabled("chatgpt"));
    assert!(!policy.unattended_enabled("claude"));

    // A repository cannot turn off what the user turned on either: the keys
    // are the operator's alone (trusted scopes only).
    fs::write(
        &repo_config_path,
        r#"
        [credentials.passkey-import]
        enabled = false
        "#,
    )
    .unwrap();
    let config = read(&paths(user_config_path));
    assert!(config.passkey_policy().import_enabled);
}
