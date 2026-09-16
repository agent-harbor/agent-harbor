// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! File layout and storage operations for credentials

use crate::{
    config::CredentialsConfig,
    crypto::{KdfParams, decrypt_credential_data, encrypt_credential_data},
    error::{Error, Result},
    types::Account,
    types::AccountRegistry,
    validation::{cleanup_stale_metadata, validate_account_name, validate_agent_type},
};
use fs2::FileExt as _;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};
use tokio::fs as async_fs;
use tokio::io::AsyncWriteExt;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

const CREDENTIAL_LOCK_TIMEOUT: Duration = Duration::from_secs(10);
const CREDENTIAL_LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(25);

/// Ensure the credentials directory structure exists with proper permissions
pub async fn ensure_credentials_dirs(config: &CredentialsConfig) -> Result<()> {
    let storage_dir = config.storage_dir()?;
    let keys_dir = config.keys_dir()?;
    let temp_dir = config.temp_dir()?;

    // Create directories with proper permissions (0700)
    create_dir_with_permissions(&storage_dir, 0o700).await?;
    create_dir_with_permissions(&keys_dir, 0o700).await?;
    create_dir_with_permissions(&temp_dir, 0o700).await?;

    Ok(())
}

/// Create a directory with specific permissions
async fn create_dir_with_permissions(path: &Path, mode: u32) -> Result<()> {
    // Silence unused-variable on non-unix: `mode` is only consulted on unix
    // where PermissionsExt exists.
    #[cfg(not(unix))]
    let _ = mode;
    match async_fs::symlink_metadata(path).await {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(Error::PermissionDenied(path.to_path_buf()));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            async_fs::create_dir_all(path).await?;
            let metadata = async_fs::symlink_metadata(path).await?;
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(Error::PermissionDenied(path.to_path_buf()));
            }
        }
        Err(e) => return Err(Error::Io(e)),
    }

    // Set permissions on Unix-like systems
    #[cfg(unix)]
    {
        let metadata = async_fs::metadata(path).await?;
        let mut permissions = metadata.permissions();
        permissions.set_mode(mode);
        async_fs::set_permissions(path, permissions).await?;
    }

    // On Windows and other platforms, we can't set Unix-style permissions
    // The OS will use default permissions, and validation will catch issues
    #[cfg(not(unix))]
    {
        // For now, just ensure the directory was created successfully
        // Windows permission handling would need more complex ACL management
        if !path.exists() {
            return Err(Error::Io(std::io::Error::other(
                "Failed to create directory on non-Unix platform",
            )));
        }
    }

    Ok(())
}

/// Load the account registry from disk
pub async fn load_registry(config: &CredentialsConfig) -> Result<AccountRegistry> {
    let accounts_file = config.accounts_file()?;

    if !accounts_file.exists() {
        return Ok(AccountRegistry::new());
    }

    let content = async_fs::read_to_string(&accounts_file).await?;
    let mut registry: AccountRegistry = toml::from_str(&content)?;

    // Clean up stale metadata (e.g., long-lived error accounts) before semantic validation.
    // This allows us to drop obviously expired/error entries even if their timestamps are
    // inconsistent (which can otherwise cause validation to fail during load).
    let removed = cleanup_stale_metadata(&mut registry);

    // Validate against schema after cleanup so only relevant entries are checked.
    validate_registry_schema(&registry)?;
    if !removed.is_empty() {
        tracing::info!(
            "Removed {} stale account(s) from registry: {:?}",
            removed.len(),
            removed
        );
    }

    Ok(registry)
}

/// Validate registry against JSON schema (with caching for performance)
fn validate_registry_schema(registry: &AccountRegistry) -> Result<()> {
    use schemars::schema_for;
    use std::sync::OnceLock;

    // Cache the compiled schema to avoid repeated compilation
    static COMPILED_SCHEMA: OnceLock<std::result::Result<jsonschema::JSONSchema, String>> =
        OnceLock::new();

    let compiled_schema = COMPILED_SCHEMA.get_or_init(|| {
        // Generate schema for AccountRegistry
        let schema = schema_for!(AccountRegistry);
        let schema_json = serde_json::to_value(&schema)
            .map_err(|e| format!("Failed to serialize schema: {}", e))?;

        // Compile and cache the schema
        jsonschema::JSONSchema::compile(&schema_json)
            .map_err(|e| format!("Failed to compile schema: {}", e))
    });

    let compiled_schema = match compiled_schema {
        Ok(schema) => schema,
        Err(err) => {
            return Err(Error::Validation(format!(
                "Schema compilation failed: {}",
                err
            )));
        }
    };

    // Convert registry to JSON for validation
    let registry_json = serde_json::to_value(registry).map_err(|e| {
        Error::Validation(format!(
            "Failed to serialize registry for validation: {}",
            e
        ))
    })?;

    // Validate using the cached compiled schema
    let validation_result = compiled_schema.validate(&registry_json);
    if let Err(errors) = validation_result {
        let error_messages: Vec<String> = errors.map(|e| e.to_string()).collect();
        return Err(Error::Validation(format!(
            "Schema validation failed: {}",
            error_messages.join(", ")
        )));
    }

    // Additional semantic validation
    for account in &registry.accounts {
        if account.name.is_empty() {
            return Err(Error::Validation(
                "Account name cannot be empty".to_string(),
            ));
        }

        // Validate account name format (reuse existing validation)
        crate::validation::validate_account_name(&account.name)?;

        // Ensure created time is not in the future (basic sanity check)
        let now = chrono::Utc::now();
        if account.created > now + chrono::Duration::hours(1) {
            return Err(Error::Validation(format!(
                "Account '{}' created time is too far in the future",
                account.name
            )));
        }

        // Ensure last_used is not before created
        if account.last_used < account.created {
            return Err(Error::Validation(format!(
                "Account '{}' last_used time is before created time",
                account.name
            )));
        }
    }

    Ok(())
}

/// Save the account registry to disk
pub async fn save_registry(config: &CredentialsConfig, registry: &AccountRegistry) -> Result<()> {
    // Ensure directories exist
    ensure_credentials_dirs(config).await?;

    let accounts_file = config.accounts_file()?;
    let content = toml::to_string_pretty(registry)?;

    // Write to temporary file first, then rename for atomicity
    let temp_file = accounts_file.with_extension("tmp");
    async_fs::write(&temp_file, &content).await?;

    // Set permissions on the temp file (0600)
    #[cfg(unix)]
    {
        let metadata = async_fs::metadata(&temp_file).await?;
        let mut permissions = metadata.permissions();
        permissions.set_mode(0o600);
        async_fs::set_permissions(&temp_file, permissions).await?;
    }

    // Atomic rename
    async_fs::rename(&temp_file, &accounts_file).await?;

    Ok(())
}

/// Get the credential file path for an account.
///
/// The new layout stores credentials as: `keys/{account_name}/{agent}.{ext}`
/// This allows the same account name to hold credentials for multiple agents.
pub fn credential_file_path(
    config: &CredentialsConfig,
    account_name: &str,
    agent: &crate::types::AgentSoftware,
    encrypted: bool,
) -> Result<std::path::PathBuf> {
    validate_account_name(account_name)?;
    validate_agent_type(agent)?;

    let keys_dir = config.keys_dir()?;
    let extension = if encrypted { "enc" } else { "json" };
    let agent_filename = agent.cli_arg(); // e.g., "codex", "claude", "cursor"
    Ok(keys_dir.join(account_name).join(format!("{}.{}", agent_filename, extension)))
}

/// Write credentials for an account respecting the account's encryption flag.
pub async fn write_account_credentials(
    config: &CredentialsConfig,
    account: &Account,
    data: &serde_json::Value,
    passphrase: Option<&str>,
    kdf_params: Option<KdfParams>,
) -> Result<std::path::PathBuf> {
    let _lock = lock_account_credentials(config, account).await?;
    write_account_credentials_while_locked(config, account, data, passphrase, kdf_params).await
}

pub(crate) async fn write_account_credentials_while_locked(
    config: &CredentialsConfig,
    account: &Account,
    data: &serde_json::Value,
    passphrase: Option<&str>,
    kdf_params: Option<KdfParams>,
) -> Result<std::path::PathBuf> {
    if account.encrypted {
        let pass = passphrase
            .ok_or_else(|| Error::Encryption("Passphrase required for encrypted account".into()))?;
        let ciphertext = encrypt_credential_data(data, pass, kdf_params)?;
        write_credential_file_while_locked(config, &account.name, &account.agent, true, &ciphertext)
            .await
    } else {
        let bytes = serde_json::to_vec(data)?;
        write_credential_file_while_locked(config, &account.name, &account.agent, false, &bytes)
            .await
    }
}

pub(crate) struct CredentialFileLock(std::fs::File);

impl Drop for CredentialFileLock {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.0);
    }
}

pub(crate) async fn lock_account_credentials(
    config: &CredentialsConfig,
    account: &Account,
) -> Result<CredentialFileLock> {
    ensure_credentials_dirs(config).await?;
    let credential_path =
        credential_file_path(config, &account.name, &account.agent, account.encrypted)?;
    let parent = credential_path
        .parent()
        .ok_or_else(|| Error::PermissionDenied(credential_path.clone()))?;
    create_dir_with_permissions(parent, 0o700).await?;
    lock_credential_file(&credential_path).await
}

pub(crate) async fn lock_credential_file(path: &Path) -> Result<CredentialFileLock> {
    let credential_path = path.to_path_buf();
    let file_name = credential_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| Error::PermissionDenied(credential_path.clone()))?;
    let lock_path = credential_path.with_file_name(format!(".{file_name}.lock"));

    tokio::task::spawn_blocking(move || {
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600).custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
        }
        let file = options.open(&lock_path)?;
        if !file.metadata()?.is_file() {
            return Err(Error::PermissionDenied(lock_path));
        }
        #[cfg(unix)]
        file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;

        let deadline = Instant::now() + CREDENTIAL_LOCK_TIMEOUT;
        loop {
            match file.try_lock_exclusive() {
                Ok(()) => break,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        return Err(Error::Io(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "timed out waiting for credential file lock",
                        )));
                    }
                    std::thread::sleep(CREDENTIAL_LOCK_RETRY_INTERVAL);
                }
                Err(error) => return Err(Error::Io(error)),
            }
        }
        Ok(CredentialFileLock(file))
    })
    .await
    .map_err(|error| {
        Error::Io(std::io::Error::other(format!(
            "credential lock task failed: {error}"
        )))
    })?
}

/// Read credentials for an account, decrypting when necessary.
pub async fn read_account_credentials(
    config: &CredentialsConfig,
    account: &Account,
    passphrase: Option<&str>,
) -> Result<serde_json::Value> {
    let path = credential_file_path(config, &account.name, &account.agent, account.encrypted)?;

    if !path.exists() {
        return Err(Error::FileCorruption(path));
    }

    let bytes = async_fs::read(&path).await?;

    if account.encrypted {
        let pass = passphrase
            .ok_or_else(|| Error::Encryption("Passphrase required for encrypted account".into()))?;
        decrypt_credential_data(&bytes, pass)
    } else {
        Ok(serde_json::from_slice(&bytes)?)
    }
}

/// Write credential payload to disk with strict permissions (0600)
pub async fn write_credential_file(
    config: &CredentialsConfig,
    account_name: &str,
    agent: &crate::types::AgentSoftware,
    encrypted: bool,
    data: &[u8],
) -> Result<std::path::PathBuf> {
    ensure_credentials_dirs(config).await?;
    let path = credential_file_path(config, account_name, agent, encrypted)?;
    if let Some(parent) = path.parent() {
        create_dir_with_permissions(parent, 0o700).await?;
    }
    let _lock = lock_credential_file(&path).await?;
    write_credential_file_while_locked(config, account_name, agent, encrypted, data).await
}

async fn write_credential_file_while_locked(
    config: &CredentialsConfig,
    account_name: &str,
    agent: &crate::types::AgentSoftware,
    encrypted: bool,
    data: &[u8],
) -> Result<std::path::PathBuf> {
    // Ensure directory structure exists
    ensure_credentials_dirs(config).await?;

    let path = credential_file_path(config, account_name, agent, encrypted)?;

    let keys_dir = config.keys_dir()?;
    create_dir_with_permissions(&keys_dir, 0o700).await?;

    if let Some(parent) = path.parent() {
        create_dir_with_permissions(parent, 0o700).await?;
    }

    atomic_write_private_file(&path, data).await?;

    Ok(path)
}

pub(crate) async fn atomic_write_private_file(path: &Path, data: &[u8]) -> Result<()> {
    reject_unsafe_existing_file(path)?;
    let temp_path = credential_temp_file_path(path)?;
    write_private_temp_file(&temp_path, data).await?;
    if let Err(e) = async_fs::rename(&temp_path, &path).await {
        let _ = async_fs::remove_file(&temp_path).await;
        return Err(Error::Io(e));
    }

    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        let parent = parent.to_path_buf();
        tokio::task::spawn_blocking(move || fs::File::open(parent)?.sync_all())
            .await
            .map_err(|error| {
                Error::Io(std::io::Error::other(format!(
                    "credential directory sync task failed: {error}"
                )))
            })??;
    }

    Ok(())
}

fn credential_temp_file_path(path: &Path) -> Result<std::path::PathBuf> {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| Error::PermissionDenied(path.to_path_buf()))?;
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    Ok(path.with_file_name(format!(
        ".{file_name}.{}.{}.{:016x}.tmp",
        std::process::id(),
        timestamp,
        rand::random::<u64>()
    )))
}

fn reject_unsafe_existing_file(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(Error::PermissionDenied(path.to_path_buf()));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::Io(e)),
    }
}

async fn write_private_temp_file(path: &Path, data: &[u8]) -> Result<()> {
    let mut options = async_fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        options.mode(0o600).custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
    }
    let mut file = options.open(path).await?;

    if let Err(e) = file.write_all(data).await {
        let _ = async_fs::remove_file(path).await;
        return Err(Error::Io(e));
    }
    if let Err(e) = file.flush().await {
        let _ = async_fs::remove_file(path).await;
        return Err(Error::Io(e));
    }
    if let Err(e) = file.sync_all().await {
        let _ = async_fs::remove_file(path).await;
        return Err(Error::Io(e));
    }

    Ok(())
}

/// Check if a credential file exists for an account
pub async fn credential_file_exists(
    config: &CredentialsConfig,
    account_name: &str,
    agent: &crate::types::AgentSoftware,
    encrypted: bool,
) -> Result<bool> {
    let path = credential_file_path(config, account_name, agent, encrypted)?;
    Ok(path.exists())
}

/// Clean up stale temporary directories
/// Removes temp directories older than the specified age in seconds
pub async fn cleanup_temp_dirs(config: &CredentialsConfig, max_age_seconds: u64) -> Result<()> {
    let temp_dir = config.temp_dir()?;

    if !temp_dir.exists() {
        return Ok(());
    }

    let mut entries = async_fs::read_dir(&temp_dir).await?;
    let now = std::time::SystemTime::now();

    while let Some(entry) = entries.next_entry().await? {
        let path = entry.path();

        // Only process directories
        if !path.is_dir() {
            continue;
        }

        // Check if directory is older than max_age_seconds
        if let Ok(metadata) = entry.metadata().await {
            if let Ok(modified) = metadata.modified() {
                if let Ok(age) = now.duration_since(modified) {
                    if age.as_secs() > max_age_seconds {
                        // Remove the stale directory
                        if let Err(e) = async_fs::remove_dir_all(&path).await {
                            tracing::warn!(
                                "Failed to remove stale temp dir {}: {}",
                                path.display(),
                                e
                            );
                        } else {
                            tracing::debug!("Removed stale temp dir: {}", path.display());
                        }
                    }
                }
            }
        }
    }

    Ok(())
}

#[cfg(unix)]
fn validate_private_dir(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        return Err(Error::PermissionDenied(path.to_path_buf()));
    }
    let mode = metadata.permissions().mode();
    if mode & 0o077 != 0 {
        return Err(Error::PermissionDenied(path.to_path_buf()));
    }
    Ok(())
}

#[cfg(unix)]
fn validate_private_file(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        return Err(Error::PermissionDenied(path.to_path_buf()));
    }
    let mode = metadata.permissions().mode();
    if mode & 0o177 != 0 {
        return Err(Error::PermissionDenied(path.to_path_buf()));
    }
    Ok(())
}

#[cfg(unix)]
fn validate_private_tree(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        return Err(Error::PermissionDenied(path.to_path_buf()));
    }
    if metadata.is_dir() {
        validate_private_dir(path)?;
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            validate_private_tree(&entry.path())?;
        }
        return Ok(());
    }
    if metadata.is_file() {
        return validate_private_file(path);
    }
    Err(Error::PermissionDenied(path.to_path_buf()))
}

/// Validate that all required directories and files have correct permissions
pub async fn validate_permissions(config: &CredentialsConfig) -> Result<()> {
    let dirs = vec![
        config.storage_dir()?,
        config.keys_dir()?,
        config.temp_dir()?,
    ];

    for dir in dirs {
        if !dir.exists() {
            return Err(Error::DirectoryNotAccessible(dir));
        }

        #[cfg(unix)]
        {
            validate_private_dir(&dir)?;
        }

        #[cfg(not(unix))]
        {
            // For non-Unix platforms, we can't enforce Unix-style permissions
            // Log a warning but continue validation since we at least verified the directory exists
            tracing::warn!(
                "Permission validation not fully supported on non-Unix platforms for directory: {}",
                dir.display()
            );
            // Continue to next directory instead of failing
        }
    }

    // Validate credential files under keys/ (if any)
    let keys_dir = config.keys_dir()?;
    if keys_dir.exists() {
        #[cfg(unix)]
        {
            validate_private_tree(&keys_dir)?;
        }

        #[cfg(not(unix))]
        {
            tracing::warn!(
                "Permission validation not fully supported on non-Unix platforms for credential tree: {}",
                keys_dir.display()
            );
        }
    }

    // Also validate accounts.toml if it exists
    let accounts_file = config.accounts_file()?;
    if accounts_file.exists() {
        #[cfg(unix)]
        {
            validate_private_file(&accounts_file)?;
        }

        #[cfg(not(unix))]
        {
            tracing::warn!(
                "Permission validation not fully supported on non-Unix platforms for file: {}",
                accounts_file.display()
            );
            // Continue validation since we at least verified the file exists
        }
    }

    Ok(())
}
