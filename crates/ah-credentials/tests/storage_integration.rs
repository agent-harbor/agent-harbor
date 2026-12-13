// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream, libc mmap/iovec);
// nothing here runs on Windows in practice, so gate the whole test
// target on unix to keep the Windows workspace build green.
#![cfg(unix)]

//! Integration tests for storage functionality

use ah_credentials::{
    config::CredentialsConfig,
    crypto::KdfParams,
    storage::{
        credential_file_path, ensure_credentials_dirs, load_registry, read_account_credentials,
        save_registry, validate_permissions, write_account_credentials, write_credential_file,
    },
    test_utils,
    types::{Account, AccountRegistry, AgentSoftware},
};
use std::collections::HashMap;
use tempfile::TempDir;

/// Create a test credentials config for the given temp dir
fn test_config(temp_dir: &TempDir) -> CredentialsConfig {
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

/// Verifies ensure_credentials_dirs creates storage, keys, and temp directories.
#[tokio::test]
async fn test_ensure_credentials_dirs() {
    let log_path = test_utils::setup_test_logging("test_ensure_credentials_dirs");

    // Write to log file for this test
    if let Err(e) = std::fs::write(&log_path, "Starting directory creation test\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    // Assert log file exists (per testing guidelines)
    assert!(
        log_path.exists(),
        "Test log file should exist at: {}",
        log_path.display()
    );

    let temp_dir = TempDir::new().unwrap();
    let config = test_config(&temp_dir);

    // Ensure directories are created
    ensure_credentials_dirs(&config).await.unwrap();

    // Write completion to log
    if let Err(e) = std::fs::write(&log_path, "Directory creation completed successfully\n") {
        panic!(
            "Failed to write completion to test log {}: {}",
            log_path.display(),
            e
        );
    }

    // Check that directories exist
    assert!(config.storage_dir().unwrap().exists());
    assert!(config.keys_dir().unwrap().exists());
    assert!(config.temp_dir().unwrap().exists());

    // Verify log file still exists after test
    assert!(
        log_path.exists(),
        "Test log file should still exist after test at: {}",
        log_path.display()
    );
}

/// Tests that load_registry rejects TOML files with missing required fields.
#[tokio::test]
async fn test_schema_validation_rejects_malformed_data() {
    let log_path = test_utils::setup_test_logging("test_schema_validation_rejects_malformed_data");

    if let Err(e) = std::fs::write(&log_path, "Testing schema validation rejection\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    let temp_dir = TempDir::new().unwrap();

    // Manually create an invalid accounts.toml file with malformed structure
    let accounts_file = temp_dir.path().join("accounts.toml");
    std::fs::write(
        &accounts_file,
        r#"
        # Invalid TOML with malformed structure - missing required fields
        [[accounts]]
        name = "test"
        # Missing required 'agent' field
        unknown_extra_field = "should fail schema validation"

        [[accounts]]
        name = ""
        agent = "codex"
        # Empty name should fail validation
        "#,
    )
    .unwrap();

    let config = test_config(&temp_dir);

    // Loading should fail due to schema validation
    let result = load_registry(&config).await;
    assert!(
        result.is_err(),
        "Schema validation should have rejected malformed data"
    );

    // Log the successful rejection
    if let Err(e) = std::fs::write(
        &log_path,
        "Schema validation correctly rejected malformed data\n",
    ) {
        panic!(
            "Failed to write completion to test log {}: {}",
            log_path.display(),
            e
        );
    }

    assert!(
        log_path.exists(),
        "Test log file should exist at: {}",
        log_path.display()
    );
}

/// Tests registry save to TOML and reload preserves all account data.
#[tokio::test]
async fn test_registry_save_load() {
    let temp_dir = TempDir::new().unwrap();
    let config = test_config(&temp_dir);

    // Create a registry with some accounts
    let mut registry = AccountRegistry::new();
    let mut account1 = Account::new("test-codex".to_string(), AgentSoftware::Codex);
    account1.add_alias("work".to_string());
    account1.encrypted = true;

    let account2 = Account::new("test-claude".to_string(), AgentSoftware::Claude);

    registry.add_account(account1);
    registry.add_account(account2);

    // Save the registry
    save_registry(&config, &registry).await.unwrap();

    // Load it back
    let loaded_registry = load_registry(&config).await.unwrap();

    // Verify contents
    assert_eq!(loaded_registry.len(), 2);

    let loaded_account1 = loaded_registry.find_account("test-codex").unwrap();
    assert_eq!(loaded_account1.name, "test-codex");
    assert_eq!(loaded_account1.agent, AgentSoftware::Codex);
    assert_eq!(loaded_account1.aliases, vec!["work"]);
    assert!(loaded_account1.encrypted);

    let loaded_account2 = loaded_registry.find_account("test-claude").unwrap();
    assert_eq!(loaded_account2.name, "test-claude");
    assert_eq!(loaded_account2.agent, AgentSoftware::Claude);
    assert!(!loaded_account2.encrypted);
}

/// Verifies empty registry can be saved and loaded correctly.
#[tokio::test]
async fn test_empty_registry_save_load() {
    let temp_dir = TempDir::new().unwrap();
    let config = test_config(&temp_dir);

    // Save empty registry
    let registry = AccountRegistry::new();
    save_registry(&config, &registry).await.unwrap();

    // Load it back
    let loaded_registry = load_registry(&config).await.unwrap();
    assert!(loaded_registry.is_empty());
}

/// Tests load_registry returns empty registry when file does not exist.
#[tokio::test]
async fn test_registry_load_nonexistent_file() {
    let temp_dir = TempDir::new().unwrap();
    let config = test_config(&temp_dir);

    // Load from non-existent file should return empty registry
    let loaded_registry = load_registry(&config).await.unwrap();
    assert!(loaded_registry.is_empty());
}

/// Verifies plain and encrypted credential files can coexist and be read back.
#[tokio::test]
async fn test_plain_and_encrypted_credentials_coexist() {
    let log_path = test_utils::setup_test_logging("test_plain_and_encrypted_credentials_coexist");

    let temp_dir = TempDir::new().unwrap();
    let config = test_config(&temp_dir);

    let mut plain = Account::new("plain".into(), AgentSoftware::Codex);
    plain.encrypted = false;
    let mut enc = Account::new("enc".into(), AgentSoftware::Claude);
    enc.encrypted = true;

    let plain_data = serde_json::json!({"token": "plain-token"});
    let enc_data = serde_json::json!({"token": "secret-token"});

    // Write both accounts
    write_account_credentials(&config, &plain, &plain_data, None, None)
        .await
        .unwrap();
    write_account_credentials(
        &config,
        &enc,
        &enc_data,
        Some("pass"),
        Some(KdfParams::secure_defaults().unwrap()),
    )
    .await
    .unwrap();

    // Ensure encrypted file does not contain plaintext token
    // Hierarchical layout: keys/{account}/{agent}.enc
    let enc_path = config.keys_dir().unwrap().join("enc").join("claude.enc");
    let enc_contents = std::fs::read(&enc_path).unwrap();
    assert!(!String::from_utf8_lossy(&enc_contents).contains("secret-token"));

    // Plain file should include plaintext
    // Hierarchical layout: keys/{account}/{agent}.json
    let plain_path = config.keys_dir().unwrap().join("plain").join("codex.json");
    let plain_contents = std::fs::read(&plain_path).unwrap();
    assert!(String::from_utf8_lossy(&plain_contents).contains("plain-token"));

    // Read back both
    let loaded_plain = read_account_credentials(&config, &plain, None).await.unwrap();
    let loaded_enc = read_account_credentials(&config, &enc, Some("pass")).await.unwrap();

    assert_eq!(plain_data, loaded_plain);
    assert_eq!(enc_data, loaded_enc);

    assert!(log_path.exists());
}

/// Tests that credentials directories are created with 0700 permissions.
#[cfg(unix)]
#[tokio::test]
async fn test_directory_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let temp_dir = TempDir::new().unwrap();
    let config = test_config(&temp_dir);

    // Create directories
    ensure_credentials_dirs(&config).await.unwrap();

    // Check permissions
    let storage_dir = config.storage_dir().unwrap();
    let keys_dir = config.keys_dir().unwrap();
    let temp_dir_path = config.temp_dir().unwrap();

    let storage_perms = std::fs::metadata(&storage_dir).unwrap().permissions();
    let keys_perms = std::fs::metadata(&keys_dir).unwrap().permissions();
    let temp_perms = std::fs::metadata(&temp_dir_path).unwrap().permissions();

    // All should have 0700 permissions (owner read/write/execute only)
    assert_eq!(storage_perms.mode() & 0o777, 0o700);
    assert_eq!(keys_perms.mode() & 0o777, 0o700);
    assert_eq!(temp_perms.mode() & 0o777, 0o700);
}

/// Verifies validate_permissions succeeds on properly created directories.
#[tokio::test]
async fn test_validate_permissions_success() {
    let temp_dir = TempDir::new().unwrap();
    let config = test_config(&temp_dir);

    // Create directories
    ensure_credentials_dirs(&config).await.unwrap();

    // Validate permissions should succeed
    validate_permissions(&config).await.unwrap();
}

/// Verifies accounts.toml is saved with 0600 permissions.
#[cfg(unix)]
#[tokio::test]
async fn test_file_permissions_accounts_toml() {
    use std::os::unix::fs::PermissionsExt;

    let temp_dir = TempDir::new().unwrap();
    let config = test_config(&temp_dir);

    // Create directories first
    ensure_credentials_dirs(&config).await.unwrap();

    // Create a registry and save it
    let mut registry = AccountRegistry::new();
    let account = Account::new("test-account".to_string(), AgentSoftware::Codex);
    registry.add_account(account);

    save_registry(&config, &registry).await.unwrap();

    // Check that accounts.toml has correct permissions (0600)
    let accounts_file = config.accounts_file().unwrap();
    assert!(accounts_file.exists());

    let file_perms = std::fs::metadata(&accounts_file).unwrap().permissions();
    assert_eq!(file_perms.mode() & 0o777, 0o600);
}

/// Tests credential files are created with 0600 permissions and pass validation.
#[cfg(unix)]
#[tokio::test]
async fn test_credential_file_permissions_and_validation() {
    use std::os::unix::fs::PermissionsExt;

    let log_path =
        test_utils::setup_test_logging("test_credential_file_permissions_and_validation");
    if let Err(e) = std::fs::write(&log_path, "Testing credential file permissions\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    let temp_dir = TempDir::new().unwrap();
    let config = test_config(&temp_dir);

    // Create credential file (plaintext for test)
    let path = write_credential_file(
        &config,
        "perm-test",
        &ah_credentials::AgentSoftware::Codex,
        false,
        br#"{ "token": "abc" }"#,
    )
    .await
    .unwrap();

    // Verify permissions 0600
    let perms = std::fs::metadata(&path).unwrap().permissions();
    assert_eq!(perms.mode() & 0o777, 0o600);

    // validate_permissions should pass with credential files present
    validate_permissions(&config).await.unwrap();

    if let Err(e) = std::fs::write(&log_path, "Credential file permission test completed\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }
}

/// Rejects raw account names that would escape keys/{account}/.
#[tokio::test]
async fn test_credential_path_rejects_account_name_traversal() {
    let log_path =
        test_utils::setup_test_logging("test_credential_path_rejects_account_name_traversal");
    if let Err(e) = std::fs::write(&log_path, "Testing account-name traversal rejection\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    let temp_dir = TempDir::new().unwrap();
    let config = test_config(&temp_dir);

    let err = credential_file_path(
        &config,
        "../outside",
        &ah_credentials::AgentSoftware::Codex,
        false,
    )
    .expect_err("path traversal account names must be rejected");
    assert!(
        matches!(err, ah_credentials::Error::InvalidAccountName(_)),
        "unexpected error: {err:?}"
    );
    assert!(
        !temp_dir.path().join("outside").exists(),
        "path construction must not create outside directories"
    );

    if let Err(e) = std::fs::write(&log_path, "Account-name traversal rejection completed\n") {
        panic!(
            "Failed to write completion to test log {}: {}",
            log_path.display(),
            e
        );
    }
}

/// Existing symlinks at a credential path must not receive secret bytes.
#[cfg(unix)]
#[tokio::test]
async fn test_write_credential_file_rejects_symlink_redirection() {
    use std::os::unix::fs::symlink;

    let log_path =
        test_utils::setup_test_logging("test_write_credential_file_rejects_symlink_redirection");
    if let Err(e) = std::fs::write(&log_path, "Testing symlink redirection rejection\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    let temp_dir = TempDir::new().unwrap();
    let config = test_config(&temp_dir);
    ensure_credentials_dirs(&config).await.unwrap();

    let account_dir = config.keys_dir().unwrap().join("symlinked");
    std::fs::create_dir_all(&account_dir).unwrap();
    let leak_target = temp_dir.path().join("outside-leak.json");
    std::fs::write(&leak_target, b"original").unwrap();
    let credential_path = account_dir.join("codex.json");
    symlink(&leak_target, &credential_path).unwrap();

    let err = write_credential_file(
        &config,
        "symlinked",
        &ah_credentials::AgentSoftware::Codex,
        false,
        br#"{ "access_token": "sk-symlink-leak" }"#,
    )
    .await
    .expect_err("credential writer must reject an existing symlink");
    assert!(
        matches!(err, ah_credentials::Error::PermissionDenied(ref p) if p == &credential_path),
        "unexpected error: {err:?}"
    );

    let leaked = std::fs::read_to_string(&leak_target).unwrap();
    assert_eq!(leaked, "original", "symlink target must not be modified");
    assert!(
        !leaked.contains("sk-symlink-leak"),
        "secret bytes must not be written through the symlink"
    );

    if let Err(e) = std::fs::write(&log_path, "Symlink redirection rejection completed\n") {
        panic!(
            "Failed to write completion to test log {}: {}",
            log_path.display(),
            e
        );
    }
}

/// A symlinked keys directory must not redirect account subdirectory creation.
#[cfg(unix)]
#[tokio::test]
async fn test_write_credential_file_rejects_symlinked_keys_dir() {
    use std::os::unix::fs::symlink;

    let log_path =
        test_utils::setup_test_logging("test_write_credential_file_rejects_symlinked_keys_dir");
    if let Err(e) = std::fs::write(&log_path, "Testing symlinked keys-dir rejection\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    let temp_dir = TempDir::new().unwrap();
    let config = test_config(&temp_dir);
    let keys_dir = config.keys_dir().unwrap();
    let redirected_keys = temp_dir.path().join("redirected-keys");
    std::fs::create_dir_all(&redirected_keys).unwrap();
    symlink(&redirected_keys, &keys_dir).unwrap();

    let err = write_credential_file(
        &config,
        "linkedkeys",
        &ah_credentials::AgentSoftware::Codex,
        false,
        br#"{ "access_token": "sk-keysdir-leak" }"#,
    )
    .await
    .expect_err("credential writer must reject a symlinked keys directory");
    assert!(
        matches!(err, ah_credentials::Error::PermissionDenied(ref p) if p == &keys_dir),
        "unexpected error: {err:?}"
    );
    assert!(
        !redirected_keys.join("linkedkeys").exists(),
        "account directory must not be created through a symlinked keys directory"
    );

    if let Err(e) = std::fs::write(&log_path, "Symlinked keys-dir rejection completed\n") {
        panic!(
            "Failed to write completion to test log {}: {}",
            log_path.display(),
            e
        );
    }
}

/// Validates nested credential files under keys/{account}/ are permission-checked.
#[cfg(unix)]
#[tokio::test]
async fn test_validate_permissions_rejects_world_readable_nested_credential_file() {
    use std::os::unix::fs::PermissionsExt;

    let log_path = test_utils::setup_test_logging(
        "test_validate_permissions_rejects_world_readable_nested_credential_file",
    );
    if let Err(e) = std::fs::write(&log_path, "Testing nested credential file permissions\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    let temp_dir = TempDir::new().unwrap();
    let config = test_config(&temp_dir);

    let path = write_credential_file(
        &config,
        "leaky-account",
        &ah_credentials::AgentSoftware::Codex,
        false,
        br#"{ "auth": { "access_token": "sk-world-readable" } }"#,
    )
    .await
    .unwrap();
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o644);
    std::fs::set_permissions(&path, perms).unwrap();

    let err = validate_permissions(&config)
        .await
        .expect_err("nested world-readable credential file must be rejected");
    assert!(
        matches!(err, ah_credentials::Error::PermissionDenied(ref p) if p == &path),
        "unexpected error: {err:?}"
    );

    if let Err(e) = std::fs::write(&log_path, "Nested credential file rejection completed\n") {
        panic!(
            "Failed to write completion to test log {}: {}",
            log_path.display(),
            e
        );
    }
}

/// Tests that stale error accounts older than 90 days are pruned on load.
#[tokio::test]
async fn test_stale_metadata_cleanup_on_load() {
    use chrono::{Duration, Utc};

    let log_path = test_utils::setup_test_logging("test_stale_metadata_cleanup_on_load");
    if let Err(e) = std::fs::write(&log_path, "Testing stale metadata cleanup during load\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }

    let temp_dir = TempDir::new().unwrap();
    let config = test_config(&temp_dir);

    // Build registry with a stale error account
    let mut registry = AccountRegistry::new();
    let mut account = Account::new("stale-account".to_string(), AgentSoftware::Codex);
    account.status = ah_credentials::types::AccountStatus::Error;
    account.last_used = Utc::now() - Duration::days(120);
    registry.add_account(account);

    save_registry(&config, &registry).await.unwrap();

    // Loading should prune the stale account
    let loaded = load_registry(&config).await.unwrap();
    assert!(
        loaded.is_empty(),
        "Stale account should have been removed on load"
    );

    if let Err(e) = std::fs::write(&log_path, "Stale metadata cleanup test completed\n") {
        panic!("Failed to write to test log {}: {}", log_path.display(), e);
    }
}

// ---------------------------------------------------------------------------
// Mutation-guided additions (storage and secret types follow-up pass).
// ---------------------------------------------------------------------------

/// Set the modification time of the directory at `path` to `age` ago.
fn age_directory(path: &std::path::Path, age: std::time::Duration) {
    let when = std::time::SystemTime::now() - age;
    std::fs::File::open(path)
        .and_then(|directory| directory.set_modified(when))
        .unwrap_or_else(|error| panic!("set the mtime of {}: {error}", path.display()));
}

/// `cleanup_temp_dirs` removes only the temp directories older than the
/// given age: fresh directories and plain files stay, and a store without a
/// temp directory is not an error.
#[tokio::test]
async fn test_cleanup_temp_dirs_removes_only_stale_directories() {
    use ah_credentials::storage::cleanup_temp_dirs;

    let log = test_utils::TestLog::new("test_cleanup_temp_dirs_removes_only_stale_directories");
    let temp_dir = TempDir::new().unwrap();
    let config = test_config(&temp_dir);

    // No temp directory yet: nothing to clean, and no error.
    cleanup_temp_dirs(&config, 60)
        .await
        .expect("a store without a temp directory cleans up as a no-op");
    assert!(!config.temp_dir().unwrap().exists());

    ensure_credentials_dirs(&config).await.unwrap();
    let temp = config.temp_dir().unwrap();
    let stale = temp.join("stale-session");
    let fresh = temp.join("fresh-session");
    let stale_file = temp.join("stale-note.txt");
    std::fs::create_dir_all(stale.join("nested")).unwrap();
    std::fs::write(stale.join("nested").join("payload.json"), b"{}").unwrap();
    std::fs::create_dir_all(&fresh).unwrap();
    std::fs::write(&stale_file, b"not a directory").unwrap();
    age_directory(&stale, std::time::Duration::from_secs(2 * 3600));
    std::fs::File::options()
        .write(true)
        .open(&stale_file)
        .and_then(|file| {
            file.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(7200))
        })
        .unwrap();

    cleanup_temp_dirs(&config, 3600).await.unwrap();
    log.append(format!(
        "after cleanup: stale={} fresh={} file={}",
        stale.exists(),
        fresh.exists(),
        stale_file.exists()
    ));

    assert!(
        !stale.exists(),
        "a temp directory older than the limit must be removed; log: {}",
        log.path().display()
    );
    assert!(fresh.exists(), "a fresh temp directory must be kept");
    assert!(
        stale_file.exists(),
        "only directories are cleaned up; a plain file must be kept"
    );
}

/// `credential_file_exists` answers for the exact (account, agent,
/// encryption) slot: false before a write, true after it, and the plain and
/// encrypted slots are distinct.
#[tokio::test]
async fn test_credential_file_exists_tracks_the_written_slot() {
    use ah_credentials::storage::credential_file_exists;

    let log = test_utils::TestLog::new("test_credential_file_exists_tracks_the_written_slot");
    let temp_dir = TempDir::new().unwrap();
    let config = test_config(&temp_dir);

    assert!(
        !credential_file_exists(&config, "probe", &AgentSoftware::Codex, false)
            .await
            .unwrap(),
        "nothing written yet; log: {}",
        log.path().display()
    );
    write_credential_file(&config, "probe", &AgentSoftware::Codex, false, b"{}")
        .await
        .unwrap();
    assert!(
        credential_file_exists(&config, "probe", &AgentSoftware::Codex, false)
            .await
            .unwrap()
    );
    assert!(
        !credential_file_exists(&config, "probe", &AgentSoftware::Codex, true)
            .await
            .unwrap(),
        "the encrypted slot is a different file"
    );
    assert!(
        !credential_file_exists(&config, "probe", &AgentSoftware::Claude, false)
            .await
            .unwrap(),
        "another agent's slot is a different file"
    );
    assert!(
        credential_file_exists(&config, "../escape", &AgentSoftware::Codex, false)
            .await
            .is_err(),
        "an invalid account name is refused, not probed"
    );
}

/// The credential writer refuses to replace a non-regular file (here a
/// FIFO) at the credential path, as `atomic_write_private_file` documents,
/// and leaves it in place.
#[tokio::test]
async fn test_write_credential_file_refuses_to_replace_a_fifo() {
    use std::os::unix::fs::FileTypeExt as _;

    let log = test_utils::TestLog::new("test_write_credential_file_refuses_to_replace_a_fifo");
    let temp_dir = TempDir::new().unwrap();
    let config = test_config(&temp_dir);
    ensure_credentials_dirs(&config).await.unwrap();

    let path = credential_file_path(&config, "fifo", &AgentSoftware::Codex, false).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let c_path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: `c_path` is a valid NUL-terminated path for the call's duration.
    let made = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
    assert_eq!(made, 0, "mkfifo: {}", std::io::Error::last_os_error());

    let error = write_credential_file(
        &config,
        "fifo",
        &AgentSoftware::Codex,
        false,
        br#"{"access_token":"fake-fifo-token"}"#,
    )
    .await
    .expect_err("a FIFO at the credential path must not be replaced");
    log.append(format!("write over a FIFO: {error}"));
    assert!(
        matches!(error, ah_credentials::Error::PermissionDenied(ref denied) if denied == &path),
        "expected PermissionDenied for {}, got {error:?}; log: {}",
        path.display(),
        log.path().display()
    );
    assert!(
        std::fs::symlink_metadata(&path).unwrap().file_type().is_fifo(),
        "the FIFO must be left in place"
    );
}

/// A regular file squatting where the keys directory belongs is refused:
/// it is neither used as the keys directory nor chmod-ed to 0700.
#[tokio::test]
async fn test_ensure_credentials_dirs_refuses_a_file_at_a_directory_path() {
    use std::os::unix::fs::PermissionsExt as _;

    let log =
        test_utils::TestLog::new("test_ensure_credentials_dirs_refuses_a_file_at_a_directory_path");
    let temp_dir = TempDir::new().unwrap();
    let config = test_config(&temp_dir);
    let keys_dir = config.keys_dir().unwrap();
    std::fs::write(&keys_dir, b"squatter").unwrap();
    std::fs::set_permissions(&keys_dir, std::fs::Permissions::from_mode(0o644)).unwrap();

    let error = ensure_credentials_dirs(&config)
        .await
        .expect_err("a file at the keys directory path must be refused");
    log.append(format!("ensure_credentials_dirs over a file: {error}"));
    assert!(
        matches!(error, ah_credentials::Error::PermissionDenied(ref denied) if denied == &keys_dir),
        "expected PermissionDenied for {}, got {error:?}; log: {}",
        keys_dir.display(),
        log.path().display()
    );
    let mode = std::fs::metadata(&keys_dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o644, "the squatting file's mode must be left alone");
    assert_eq!(std::fs::read(&keys_dir).unwrap(), b"squatter");
}

/// The registry's lock file is never opened through a symlink: a planted
/// link at `.accounts.toml.lock` makes the save fail, and nothing is created
/// at the link's target.
#[tokio::test]
async fn test_save_registry_refuses_a_symlinked_lock_file() {
    let log = test_utils::TestLog::new("test_save_registry_refuses_a_symlinked_lock_file");
    let temp_dir = TempDir::new().unwrap();
    let config = test_config(&temp_dir);
    ensure_credentials_dirs(&config).await.unwrap();

    let outside = TempDir::new().unwrap();
    let target = outside.path().join("planted-lock-target");
    let lock_path = config.storage_dir().unwrap().join(".accounts.toml.lock");
    std::os::unix::fs::symlink(&target, &lock_path).unwrap();

    let mut registry = AccountRegistry::new();
    registry.add_account(Account::new("locked".into(), AgentSoftware::Codex));
    let outcome = save_registry(&config, &registry).await;
    log.append(format!("save through a symlinked lock: {outcome:?}"));

    assert!(
        outcome.is_err(),
        "the registry lock must not be taken through a symlink; log: {}",
        log.path().display()
    );
    assert!(
        !target.exists(),
        "nothing may be created at the symlinked lock's target"
    );
    assert!(
        !config.accounts_file().unwrap().exists(),
        "no registry is published without its lock"
    );
}

/// Write `registry` to `accounts.toml` as-is, bypassing the save path, so a
/// test can stage entries that `load_registry` must judge.
fn stage_registry(config: &CredentialsConfig, registry: &AccountRegistry) {
    std::fs::create_dir_all(config.storage_dir().unwrap()).unwrap();
    std::fs::write(
        config.accounts_file().unwrap(),
        toml::to_string_pretty(registry).unwrap(),
    )
    .unwrap();
}

/// `load_registry` checks each account's timestamps: a creation time up to
/// an hour ahead (clock skew) is accepted, one further ahead is refused, and
/// so is a `last_used` before `created`.
#[tokio::test]
async fn test_load_registry_checks_account_timestamps() {
    let log = test_utils::TestLog::new("test_load_registry_checks_account_timestamps");
    let temp_dir = TempDir::new().unwrap();
    let config = test_config(&temp_dir);
    let now = chrono::Utc::now();

    let mut skewed = Account::new("skewed".into(), AgentSoftware::Codex);
    skewed.created = now + chrono::Duration::minutes(30);
    skewed.last_used = skewed.created + chrono::Duration::minutes(1);
    let mut used = Account::new("used".into(), AgentSoftware::Claude);
    used.created = now - chrono::Duration::days(2);
    used.last_used = now - chrono::Duration::days(1);
    let mut ok = AccountRegistry::new();
    ok.add_account(skewed);
    ok.add_account(used);
    stage_registry(&config, &ok);
    let loaded = load_registry(&config).await.unwrap_or_else(|error| {
        panic!(
            "creation up to an hour ahead and a later last_used must load: {error}; log: {}",
            log.path().display()
        )
    });
    assert_eq!(loaded.len(), 2);

    let mut future = Account::new("future".into(), AgentSoftware::Codex);
    future.created = now + chrono::Duration::hours(3);
    future.last_used = future.created;
    let mut too_far = AccountRegistry::new();
    too_far.add_account(future);
    stage_registry(&config, &too_far);
    let error = load_registry(&config)
        .await
        .expect_err("an account created three hours ahead must be refused");
    log.append(format!("future account: {error}"));
    assert!(
        matches!(error, ah_credentials::Error::Validation(ref message) if message.contains("future")),
        "unexpected error: {error:?}"
    );

    let mut backwards = Account::new("backwards".into(), AgentSoftware::Codex);
    backwards.created = now - chrono::Duration::days(1);
    backwards.last_used = now - chrono::Duration::days(2);
    let mut inverted = AccountRegistry::new();
    inverted.add_account(backwards);
    stage_registry(&config, &inverted);
    let error = load_registry(&config)
        .await
        .expect_err("last_used before created must be refused");
    log.append(format!("inverted timestamps: {error}"));
    assert!(
        matches!(error, ah_credentials::Error::Validation(ref message) if message.contains("last_used")),
        "unexpected error: {error:?}"
    );
}

/// `record_browser_profile` edits exactly the named account of the named
/// agent, in place, whether `accounts.toml` holds `[[accounts]]` tables or an
/// inline array, and answers `false` without creating a registry when there
/// is none.
#[tokio::test]
async fn test_record_browser_profile_edits_inline_arrays_and_tolerates_no_registry() {
    use ah_credentials::storage::record_browser_profile;

    let log = test_utils::TestLog::new(
        "test_record_browser_profile_edits_inline_arrays_and_tolerates_no_registry",
    );
    let temp_dir = TempDir::new().unwrap();
    let config = test_config(&temp_dir);

    assert!(
        !record_browser_profile(&config, "nobody", &AgentSoftware::Claude, "profile-a")
            .await
            .expect("no registry is not an error"),
        "there is no account to record a profile for; log: {}",
        log.path().display()
    );
    assert!(
        !config.accounts_file().unwrap().exists(),
        "recording a profile must not create a registry"
    );

    // The same registry a save writes, with its `[[accounts]]` tables
    // rewritten as one inline array (`accounts = [{ ... }]`). The target is
    // the last entry; the entries before it share its agent or its name
    // prefix, so only an exact (name, agent) match edits the right one.
    let mut registry = AccountRegistry::new();
    registry.add_account(Account::new("neighbour".into(), AgentSoftware::Claude));
    registry.add_account(Account::new("inline-codex".into(), AgentSoftware::Codex));
    registry.add_account(Account::new("inline".into(), AgentSoftware::Claude));
    let mut document: toml_edit::Document =
        toml::to_string_pretty(&registry).unwrap().parse().unwrap();
    let tables = document
        .remove("accounts")
        .and_then(|item| item.into_array_of_tables().ok())
        .expect("a saved registry writes [[accounts]] tables");
    document.insert("accounts", toml_edit::value(tables.into_array()));
    let inline_text = document.to_string();
    assert!(
        inline_text.contains("accounts = [{"),
        "the staged registry must use an inline array: {inline_text}"
    );
    std::fs::create_dir_all(config.storage_dir().unwrap()).unwrap();
    std::fs::write(config.accounts_file().unwrap(), inline_text).unwrap();

    assert!(
        !record_browser_profile(&config, "inline", &AgentSoftware::Codex, "profile-x")
            .await
            .expect("an inline-array registry is editable"),
        "no account is named `inline` for Codex"
    );
    assert!(
        record_browser_profile(&config, "inline", &AgentSoftware::Claude, "profile-b")
            .await
            .expect("an inline-array registry is editable"),
        "the inline account exists"
    );
    let reloaded = load_registry(&config).await.unwrap();
    let profile_of = |name: &str| {
        reloaded
            .accounts
            .iter()
            .find(|account| account.name == name)
            .unwrap_or_else(|| panic!("account {name} must survive the edit"))
            .browser_profile
            .clone()
    };
    log.append(format!(
        "profiles: inline={:?} neighbour={:?} inline-codex={:?}",
        profile_of("inline"),
        profile_of("neighbour"),
        profile_of("inline-codex")
    ));
    assert_eq!(profile_of("inline").as_deref(), Some("profile-b"));
    assert_eq!(
        profile_of("neighbour"),
        None,
        "another account of the same agent must not be edited; log: {}",
        log.path().display()
    );
    assert_eq!(profile_of("inline-codex"), None);

    // The usual `[[accounts]]` layout, as `save_registry` writes it.
    let tables_dir = TempDir::new().unwrap();
    let tables_config = test_config(&tables_dir);
    let mut saved = AccountRegistry::new();
    saved.add_account(Account::new("tabled".into(), AgentSoftware::Codex));
    save_registry(&tables_config, &saved).await.unwrap();
    assert!(
        record_browser_profile(&tables_config, "tabled", &AgentSoftware::Codex, "profile-t")
            .await
            .expect("an [[accounts]] registry is editable"),
        "the tabled account exists"
    );
    let reloaded = load_registry(&tables_config).await.unwrap();
    assert_eq!(
        reloaded.find_account("tabled").unwrap().browser_profile.as_deref(),
        Some("profile-t")
    );

    // A registry path that exists but cannot be read is an error, not "no
    // registry" (and so not "no such account").
    let blocked_dir = TempDir::new().unwrap();
    let blocked_config = test_config(&blocked_dir);
    std::fs::create_dir_all(blocked_config.accounts_file().unwrap()).unwrap();
    let outcome = record_browser_profile(
        &blocked_config,
        "inline",
        &AgentSoftware::Claude,
        "profile-c",
    )
    .await;
    log.append(format!("directory at accounts.toml: {outcome:?}"));
    assert!(
        outcome.is_err(),
        "an unreadable registry must be reported, got {outcome:?}; log: {}",
        log.path().display()
    );
}

/// Reading an executor's scoped credential before that executor has one is
/// reported as `AccountNotFound`, even while another executor of the same
/// account holds one; any other read failure (here a directory where the
/// object belongs) stays an I/O error, so callers can tell "nothing stored
/// yet" from an unreadable object, as `read_scoped_credential` documents.
#[tokio::test]
async fn test_read_scoped_credential_reports_a_missing_object_as_not_found() {
    use ah_credentials::{
        CredentialKind, ExecutorId,
        storage::{read_scoped_credential, scoped_credential_file_path, write_scoped_credential},
    };

    let log = test_utils::TestLog::new(
        "test_read_scoped_credential_reports_a_missing_object_as_not_found",
    );
    let temp_dir = TempDir::new().unwrap();
    let config = test_config(&temp_dir);
    let first = ExecutorId::new("executor-one").unwrap();
    let second = ExecutorId::new("executor-two").unwrap();
    let kind = CredentialKind::RotatingToken;

    let written = write_scoped_credential(
        &config,
        "scoped",
        &AgentSoftware::Claude,
        kind,
        Some(&first),
        false,
        b"first executor's lineage",
    )
    .await
    .unwrap();
    assert_eq!(
        written,
        scoped_credential_file_path(
            &config,
            "scoped",
            &AgentSoftware::Claude,
            kind,
            Some(&first),
            false
        )
        .unwrap(),
        "the writer reports where it wrote; log: {}",
        log.path().display()
    );
    assert_eq!(
        read_scoped_credential(
            &config,
            "scoped",
            &AgentSoftware::Claude,
            kind,
            Some(&first),
            false
        )
        .await
        .unwrap(),
        b"first executor's lineage"
    );

    let error = read_scoped_credential(
        &config,
        "scoped",
        &AgentSoftware::Claude,
        kind,
        Some(&second),
        false,
    )
    .await
    .expect_err("the second executor has no credential yet");
    log.append(format!("missing scoped credential: {error}"));
    assert!(
        matches!(error, ah_credentials::Error::AccountNotFound(_)),
        "a missing scoped credential must be AccountNotFound, got {error:?}; log: {}",
        log.path().display()
    );

    // A directory where the second executor's object belongs: present, but
    // unreadable as a file. That is not "nothing stored yet".
    let blocked = scoped_credential_file_path(
        &config,
        "scoped",
        &AgentSoftware::Claude,
        kind,
        Some(&second),
        false,
    )
    .unwrap();
    std::fs::create_dir_all(&blocked).unwrap();
    let error = read_scoped_credential(
        &config,
        "scoped",
        &AgentSoftware::Claude,
        kind,
        Some(&second),
        false,
    )
    .await
    .expect_err("a directory is not a readable credential");
    log.append(format!("directory at the object path: {error}"));
    assert!(
        matches!(error, ah_credentials::Error::Io(_)),
        "an unreadable object must stay an I/O error, got {error:?}; log: {}",
        log.path().display()
    );
}
