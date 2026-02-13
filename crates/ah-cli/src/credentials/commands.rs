// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLI surface for credentials management commands (milestone M4).
#![allow(clippy::disallowed_methods)] // CLI is allowed to print to stdout/stderr

use crate::config::{self, ConfigResult};
use ah_agents::{
    AcquisitionOptions, CredentialAcquirer, claude::ClaudeAgent, codex::CodexAgent,
    cursor::CursorAgent,
};
use ah_credentials::{
    AccountRegistry, AccountStatus, AgentSoftware, CredentialsConfig,
    storage::{
        cleanup_temp_dirs, credential_file_path, read_account_credentials,
        write_account_credentials,
    },
    validation::validate_account_name,
};
use anyhow::Result;
use chrono::Utc;
use clap::{Args, Subcommand, ValueEnum};
use crossterm::style::Stylize;
use serde_json::json;
use std::collections::BTreeMap;
use std::io::Write;

#[derive(Debug, Clone, Args)]
pub struct CredentialsArgs {
    /// Emit JSON instead of human output
    #[arg(long)]
    pub json: bool,

    /// Render compact human output
    #[arg(long)]
    pub compact: bool,

    #[command(subcommand)]
    pub command: CredentialCommands,
}

#[derive(Debug, Clone, Subcommand)]
pub enum CredentialCommands {
    /// Acquire and store credentials for an agent
    Add {
        /// Agent to acquire credentials for
        #[arg(value_enum)]
        agent: AgentKind,
        /// Account name/label (auto-generated when omitted)
        name: Option<String>,
        /// Store credentials encrypted at rest
        #[arg(long)]
        encrypted: bool,
        /// Passphrase to use for encryption (falls back to prompt)
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Import existing credentials from the system (home directory, keychain, etc.)
    Import {
        /// Agent to import credentials for
        #[arg(value_enum)]
        agent: AgentKind,
        /// Account name/label (auto-generated when omitted)
        name: Option<String>,
        /// Store credentials encrypted at rest
        #[arg(long)]
        encrypted: bool,
        /// Passphrase to use for encryption (falls back to prompt)
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// List stored credential accounts
    List,
    /// Remove an account and its credentials
    Remove {
        /// Account name or alias
        account: String,
    },
    /// Verify an account by reading its stored credentials
    Verify {
        /// Account name or alias
        account: String,
        /// Passphrase for encrypted accounts
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Re-authenticate an account by re-running acquisition
    Reauth {
        /// Account name or alias
        account: String,
        /// Passphrase for encrypted accounts
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Encrypt an existing plaintext account
    Encrypt {
        /// Account name or alias
        account: String,
        /// Passphrase to encrypt with
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Decrypt an encrypted account into plaintext
    Decrypt {
        /// Account name or alias
        account: String,
        /// Passphrase to decrypt with
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Show encryption status for accounts
    EncryptStatus {
        /// Optional account filter
        account: Option<String>,
    },
    /// Migrate legacy credentials to new storage layout
    ///
    /// Moves credentials from flat files (keys/{name}.json) to the new
    /// hierarchical layout (keys/{name}/{agent}.json). This allows the
    /// same account name to be used for different agents.
    Migrate {
        /// Only show what would be migrated, don't actually move files
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, ValueEnum)]
pub enum AgentKind {
    Codex,
    Claude,
    Cursor,
}

impl CredentialsArgs {
    /// Execute the credential command set.
    pub async fn run(self, config: &ConfigResult) -> Result<()> {
        let mut credentials_config = CredentialsConfig::from_resolved_config(
            &config.resolved_json,
            config::base_config_dir(&config.paths),
        )?;

        // Ensure AH_HOME override in tests still works for storage resolution
        if credentials_config.base_config_dir.is_none() {
            credentials_config.base_config_dir = Some(config::base_config_dir(&config.paths));
        }

        match self.command {
            CredentialCommands::Add {
                agent,
                name,
                encrypted,
                passphrase,
            } => {
                let pass = maybe_prompt_passphrase(passphrase, encrypted, "Enter passphrase: ")?;
                add_account(agent, name, encrypted, pass.as_deref(), &credentials_config).await
            }
            CredentialCommands::Import {
                agent,
                name,
                encrypted,
                passphrase,
            } => {
                let pass = maybe_prompt_passphrase(passphrase, encrypted, "Enter passphrase: ")?;
                import_account(
                    agent,
                    name,
                    encrypted,
                    pass.as_deref(),
                    &credentials_config,
                    self.json,
                )
                .await
            }
            CredentialCommands::List => {
                list_accounts(&credentials_config, self.json, self.compact).await
            }
            CredentialCommands::Remove { account } => {
                remove_account(&credentials_config, &account, self.json).await
            }
            CredentialCommands::Verify {
                account,
                passphrase,
            } => {
                verify_account(
                    &credentials_config,
                    &account,
                    passphrase.as_deref(),
                    self.json,
                )
                .await
            }
            CredentialCommands::Reauth {
                account,
                passphrase,
            } => {
                reauth_account(
                    &credentials_config,
                    &account,
                    passphrase.as_deref(),
                    self.json,
                )
                .await
            }
            CredentialCommands::Encrypt {
                account,
                passphrase,
            } => {
                let pass = maybe_prompt_passphrase(passphrase, true, "Encryption passphrase: ")?;
                encrypt_account(&credentials_config, &account, pass.as_deref(), self.json).await
            }
            CredentialCommands::Decrypt {
                account,
                passphrase,
            } => {
                let pass = maybe_prompt_passphrase(passphrase, true, "Decryption passphrase: ")?;
                decrypt_account(&credentials_config, &account, pass.as_deref(), self.json).await
            }
            CredentialCommands::EncryptStatus { account } => {
                encrypt_status(
                    &credentials_config,
                    account.as_deref(),
                    self.json,
                    self.compact,
                )
                .await
            }
            CredentialCommands::Migrate { dry_run } => {
                migrate_credentials(&credentials_config, dry_run, self.json).await
            }
        }
    }
}

fn maybe_prompt_passphrase(
    provided: Option<String>,
    needed: bool,
    prompt: &str,
) -> Result<Option<String>> {
    if !needed {
        return Ok(None);
    }

    if let Some(pass) = provided {
        return Ok(Some(pass));
    }

    // Fallback to simple stdin prompt (echoed); avoids extra deps.
    eprint!("{}", prompt);
    std::io::stderr().flush()?;
    let mut buf = String::new();
    std::io::stdin().read_line(&mut buf)?;
    Ok(Some(buf.trim_end().to_string()))
}

async fn add_account(
    agent: AgentKind,
    name: Option<String>,
    encrypted: bool,
    passphrase: Option<&str>,
    config: &CredentialsConfig,
) -> Result<()> {
    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;

    let account_name = name.unwrap_or_else(|| auto_name(&agent));
    validate_account_name(&account_name)
        .map_err(|e| anyhow::anyhow!("Invalid account name '{}': {}", account_name, e))?;

    // Convert AgentKind to AgentSoftware for validation
    let agent_software = agent_kind_to_software(&agent);

    // Check for (name, agent) conflict - same name allowed for different agents
    if !registry.is_name_available_for_agent(&account_name, &agent_software).await {
        anyhow::bail!(
            "Account '{}' already exists for {} agent",
            account_name,
            agent_software.cli_arg()
        );
    }

    // Check if the name is used as an alias (aliases must be globally unique)
    if registry.is_alias_taken(&account_name).await {
        anyhow::bail!("'{}' is already used as an alias", account_name);
    }

    let acquisition = match agent {
        AgentKind::Codex => {
            acquire(
                &CodexAgent::new(),
                &account_name,
                encrypted,
                passphrase,
                config,
            )
            .await?
        }
        AgentKind::Claude => {
            acquire(
                &ClaudeAgent::new(),
                &account_name,
                encrypted,
                passphrase,
                config,
            )
            .await?
        }
        AgentKind::Cursor => {
            acquire(
                &CursorAgent::new(),
                &account_name,
                encrypted,
                passphrase,
                config,
            )
            .await?
        }
    };

    print_add_output(&acquisition.account, &acquisition.credential_file, false);
    Ok(())
}

async fn acquire<A: CredentialAcquirer>(
    acquirer: &A,
    account_name: &str,
    encrypted: bool,
    passphrase: Option<&str>,
    config: &CredentialsConfig,
) -> Result<crate::credentials::StoredAcquisition> {
    let service = crate::credentials::AcquisitionService::new(config.clone());
    let opts = AcquisitionOptions::with_temp_root(config.temp_dir()?);
    let stored = service
        .acquire_and_store(acquirer, account_name, encrypted, passphrase, Some(opts))
        .await?;

    // Cleanup stale temp dirs opportunistically
    let _ = cleanup_temp_dirs(config, 24 * 3600).await;
    Ok(stored)
}

/// Convert CLI AgentKind to AgentSoftware
fn agent_kind_to_software(agent: &AgentKind) -> ah_credentials::AgentSoftware {
    match agent {
        AgentKind::Codex => ah_credentials::AgentSoftware::Codex,
        AgentKind::Claude => ah_credentials::AgentSoftware::Claude,
        AgentKind::Cursor => ah_credentials::AgentSoftware::CursorCli,
    }
}

/// Import existing credentials from the system without re-authenticating.
///
/// This reads credentials from the user's home directory, keychain, or environment
/// variables (depending on the agent) and stores them in AH's credential storage.
async fn import_account(
    agent: AgentKind,
    name: Option<String>,
    encrypted: bool,
    passphrase: Option<&str>,
    config: &CredentialsConfig,
    json_output: bool,
) -> Result<()> {
    use ah_credentials::{Account, storage::write_account_credentials};

    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;

    let account_name = name.unwrap_or_else(|| auto_name(&agent));
    validate_account_name(&account_name)
        .map_err(|e| anyhow::anyhow!("Invalid account name '{}': {}", account_name, e))?;

    // Convert AgentKind to AgentSoftware for validation
    let agent_software = agent_kind_to_software(&agent);

    // Check for (name, agent) conflict - same name allowed for different agents
    if !registry.is_name_available_for_agent(&account_name, &agent_software).await {
        anyhow::bail!(
            "Account '{}' already exists for {} agent",
            account_name,
            agent_software.cli_arg()
        );
    }

    // Check if the name is used as an alias (aliases must be globally unique)
    if registry.is_alias_taken(&account_name).await {
        anyhow::bail!("'{}' is already used as an alias", account_name);
    }

    // Read credentials from the system using agent-specific logic
    let (credentials, agent_software) = match agent {
        AgentKind::Codex => {
            let agent = CodexAgent::new();
            let creds = agent.read_system_credentials().await.map_err(|e| {
                anyhow::anyhow!(
                    "Failed to read Codex credentials from system: {}\n\
                     Hint: Ensure you are logged in via 'codex login' or CODEX_HOME is set correctly.",
                    e
                )
            })?;
            (creds, ah_credentials::AgentSoftware::Codex)
        }
        AgentKind::Claude => {
            let agent = ClaudeAgent::new();
            let creds = agent.read_system_credentials().await.map_err(|e| {
                anyhow::anyhow!(
                    "Failed to read Claude credentials from system: {}\n\
                     Hint: On macOS, credentials are in Keychain. On Linux, check ~/.claude/.credentials.json",
                    e
                )
            })?;
            (creds, ah_credentials::AgentSoftware::Claude)
        }
        AgentKind::Cursor => {
            let agent = CursorAgent::new();
            let creds = agent.read_system_credentials().await.map_err(|e| {
                anyhow::anyhow!(
                    "Failed to read Cursor credentials from system: {}\n\
                     Hint: Ensure you are logged into Cursor IDE.",
                    e
                )
            })?;
            (creds, ah_credentials::AgentSoftware::CursorCli)
        }
    };

    // Create account metadata
    let mut account = Account::new(account_name.clone(), agent_software);
    account.encrypted = encrypted;
    account.status = AccountStatus::Active;
    account.last_used = Utc::now();

    // Store in registry
    registry.add_account(account.clone()).await?;
    registry.save().await?;

    // Write credential file
    let kdf = if encrypted {
        Some(config.kdf_params()?)
    } else {
        None
    };

    let credential_file =
        write_account_credentials(config, &account, &credentials, passphrase, kdf).await?;

    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "action": "imported",
                "account": account_name,
                "agent": format!("{:?}", agent),
                "encrypted": encrypted,
                "credential_file": credential_file.display().to_string()
            }))?
        );
    } else {
        print_add_output(&account, &credential_file, true);
    }

    Ok(())
}

async fn list_accounts(config: &CredentialsConfig, json: bool, compact: bool) -> Result<()> {
    let registry = load_registry(config).await?;
    let accounts = registry.all_accounts().await;

    if json {
        let payload = json!({ "accounts": accounts });
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }

    if accounts.is_empty() {
        println!("No stored credentials.");
        return Ok(());
    }

    let mut grouped: BTreeMap<String, Vec<_>> = BTreeMap::new();
    for acct in &accounts {
        let key = format!("{:?}", acct.agent);
        grouped.entry(key).or_default().push(acct);
    }

    for (agent, list) in grouped {
        println!("{} Accounts:", agent);
        for acct in list {
            if compact {
                println!("- {} [{}]", acct.name, status_label(&acct.status, true));
            } else {
                println!(
                    "  {} {} (aliases: {})",
                    acct.name,
                    status_label(&acct.status, false),
                    if acct.aliases.is_empty() {
                        "-".to_string()
                    } else {
                        acct.aliases.join(", ")
                    }
                );
            }
        }
        println!();
    }

    Ok(())
}

async fn remove_account(config: &CredentialsConfig, identifier: &str, json: bool) -> Result<()> {
    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;

    let target = registry
        .find_account(identifier)
        .await
        .ok_or_else(|| anyhow::anyhow!("Account '{}' not found", identifier))?;

    registry
        .remove_account(&target.name)
        .await?
        .ok_or_else(|| anyhow::anyhow!("Account '{}' not found", identifier))?;
    registry.save().await?;

    // Remove credential files (both enc/plain if present, both new and legacy layouts)
    for encrypted in [true, false] {
        // New layout: keys/{account}/{agent}.{ext}
        let path = credential_file_path(config, &target.name, &target.agent, encrypted)?;
        if path.exists() {
            let _ = tokio::fs::remove_file(&path).await;
        }
        // Also try to remove account directory if empty
        if let Some(parent) = path.parent() {
            let _ = tokio::fs::remove_dir(parent).await; // Only succeeds if empty
        }
        // Legacy layout: keys/{account}.{ext}
        let legacy_path =
            ah_credentials::storage::credential_file_path_legacy(config, &target.name, encrypted)?;
        if legacy_path.exists() {
            let _ = tokio::fs::remove_file(&legacy_path).await;
        }
    }

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "removed": target.name }))?
        );
    } else {
        println!("Removed credentials for account '{}'", target.name);
    }
    Ok(())
}

async fn verify_account(
    config: &CredentialsConfig,
    identifier: &str,
    passphrase: Option<&str>,
    json: bool,
) -> Result<()> {
    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;

    let mut account = registry
        .find_account(identifier)
        .await
        .ok_or_else(|| anyhow::anyhow!("Account '{}' not found", identifier))?;

    let data = read_account_credentials(config, &account, passphrase).await?;
    // A simple verification: ensure we can parse JSON and bump last_used/status.
    if data.is_object() {
        account.status = AccountStatus::Active;
        account.last_used = Utc::now();
        registry.remove_account(&account.name).await?;
        registry.add_account(account.clone()).await?;
        registry.save().await?;

        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "account": account.name,
                    "status": "active"
                }))?
            );
        } else {
            println!("{} verified successfully", account.name.as_str().green());
        }
        Ok(())
    } else {
        anyhow::bail!(
            "Credential payload for '{}' is not valid JSON object",
            account.name
        );
    }
}

async fn reauth_account(
    config: &CredentialsConfig,
    identifier: &str,
    passphrase: Option<&str>,
    json: bool,
) -> Result<()> {
    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;

    let existing = registry
        .find_account(identifier)
        .await
        .ok_or_else(|| anyhow::anyhow!("Account '{}' not found", identifier))?;

    let acq = match existing.agent {
        AgentSoftware::Codex => {
            acquire(
                &CodexAgent::new(),
                &existing.name,
                existing.encrypted,
                passphrase,
                config,
            )
            .await?
        }
        AgentSoftware::Claude => {
            acquire(
                &ClaudeAgent::new(),
                &existing.name,
                existing.encrypted,
                passphrase,
                config,
            )
            .await?
        }
        AgentSoftware::CursorCli => {
            acquire(
                &CursorAgent::new(),
                &existing.name,
                existing.encrypted,
                passphrase,
                config,
            )
            .await?
        }
        _ => {
            anyhow::bail!(
                "Agent '{}' does not support credential re-authentication",
                existing.agent.cli_arg()
            );
        }
    };

    let mut updated = existing.clone();
    updated.status = if acq.acquisition.is_expired() {
        AccountStatus::Expired
    } else {
        AccountStatus::Active
    };
    updated.last_used = Utc::now();

    registry.remove_account(&existing.name).await?;
    registry.add_account(updated.clone()).await?;
    registry.save().await?;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "account": updated.name,
                "status": format!("{:?}", updated.status)
            }))?
        );
    } else {
        println!("Re-authenticated {}", updated.name.as_str().green());
    }
    Ok(())
}

async fn encrypt_account(
    config: &CredentialsConfig,
    identifier: &str,
    passphrase: Option<&str>,
    json: bool,
) -> Result<()> {
    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;

    let mut account = registry
        .find_account(identifier)
        .await
        .ok_or_else(|| anyhow::anyhow!("Account '{}' not found", identifier))?;

    if account.encrypted {
        anyhow::bail!("Account '{}' is already encrypted", account.name);
    }

    let data = read_account_credentials(config, &account, None).await?;
    account.encrypted = true;
    let kdf = Some(config.kdf_params()?);
    write_account_credentials(config, &account, &data, passphrase, kdf).await?;

    // Remove plaintext (both new and legacy layouts)
    let plain = credential_file_path(config, &account.name, &account.agent, false)?;
    if plain.exists() {
        let _ = tokio::fs::remove_file(&plain).await;
    }
    let legacy_plain =
        ah_credentials::storage::credential_file_path_legacy(config, &account.name, false)?;
    if legacy_plain.exists() {
        let _ = tokio::fs::remove_file(&legacy_plain).await;
    }

    registry.remove_account(&account.name).await?;
    registry.add_account(account.clone()).await?;
    registry.save().await?;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "account": account.name,
                "encrypted": true
            }))?
        );
    } else {
        println!("Encrypted account {}", account.name.as_str().green());
    }
    Ok(())
}

async fn decrypt_account(
    config: &CredentialsConfig,
    identifier: &str,
    passphrase: Option<&str>,
    json: bool,
) -> Result<()> {
    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;

    let mut account = registry
        .find_account(identifier)
        .await
        .ok_or_else(|| anyhow::anyhow!("Account '{}' not found", identifier))?;

    if !account.encrypted {
        anyhow::bail!("Account '{}' is not encrypted", account.name);
    }

    let data = read_account_credentials(config, &account, passphrase).await?;
    account.encrypted = false;
    write_account_credentials(config, &account, &data, None, None).await?;

    // Remove encrypted payload (both new and legacy layouts)
    let enc = credential_file_path(config, &account.name, &account.agent, true)?;
    if enc.exists() {
        let _ = tokio::fs::remove_file(&enc).await;
    }
    let legacy_enc =
        ah_credentials::storage::credential_file_path_legacy(config, &account.name, true)?;
    if legacy_enc.exists() {
        let _ = tokio::fs::remove_file(&legacy_enc).await;
    }

    registry.remove_account(&account.name).await?;
    registry.add_account(account.clone()).await?;
    registry.save().await?;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "account": account.name,
                "encrypted": false
            }))?
        );
    } else {
        println!("Decrypted account {}", account.name.as_str().green());
    }
    Ok(())
}

async fn encrypt_status(
    config: &CredentialsConfig,
    filter: Option<&str>,
    json: bool,
    compact: bool,
) -> Result<()> {
    let registry = load_registry(config).await?;
    let mut accounts = registry.all_accounts().await;
    if let Some(f) = filter {
        accounts.retain(|a| a.name == f || a.aliases.iter().any(|al| al == f));
    }

    if accounts.is_empty() {
        anyhow::bail!("No matching accounts found");
    }

    if json {
        let payload: serde_json::Value = json!({
            "accounts": accounts.iter().map(|a| json!({
                "name": a.name,
                "encrypted": a.encrypted
            })).collect::<Vec<_>>()
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        for acct in accounts {
            let state = if acct.encrypted {
                "encrypted"
            } else {
                "plaintext"
            };
            if compact {
                println!("{} ({})", acct.name, state);
            } else {
                println!(
                    "{}: {}",
                    acct.name,
                    if acct.encrypted {
                        state.green()
                    } else {
                        state.yellow()
                    }
                );
            }
        }
    }

    Ok(())
}

fn auto_name(agent: &AgentKind) -> String {
    let ts = Utc::now().format("%Y%m%d%H%M%S");
    format!("{}-{}", format!("{:?}", agent).to_lowercase(), ts)
}

async fn load_registry(config: &CredentialsConfig) -> Result<AccountRegistry> {
    let registry = AccountRegistry::new(config.clone());
    registry.load().await.map(|_| registry).map_err(|e| anyhow::anyhow!(e))
}

fn status_label(status: &AccountStatus, compact: bool) -> String {
    match status {
        AccountStatus::Active => {
            if compact {
                "active".to_string()
            } else {
                "active".green().to_string()
            }
        }
        AccountStatus::Expired => {
            if compact {
                "expired".to_string()
            } else {
                "expired".yellow().to_string()
            }
        }
        AccountStatus::Inactive => {
            if compact {
                "inactive".to_string()
            } else {
                "inactive".dark_grey().to_string()
            }
        }
        AccountStatus::Error => {
            if compact {
                "error".to_string()
            } else {
                "error".red().to_string()
            }
        }
    }
}

fn print_add_output(account: &ah_credentials::Account, path: &std::path::Path, imported: bool) {
    let action = if imported { "Imported" } else { "Stored" };
    println!(
        "{} credentials for {} at {}",
        action,
        account.name.as_str().green(),
        path.display()
    );
}

/// Migrate legacy credentials from flat files to the new hierarchical layout.
///
/// Moves credentials from: keys/{name}.json
/// To: keys/{name}/{agent}.json
///
/// This allows the same account name to be used across different agents.
async fn migrate_credentials(
    config: &CredentialsConfig,
    dry_run: bool,
    json_output: bool,
) -> Result<()> {
    use ah_credentials::storage::credential_file_path_legacy;

    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;

    let accounts = registry.all_accounts().await;

    let mut migrated = Vec::new();
    let mut skipped = Vec::new();
    let mut errors = Vec::new();

    for account in &accounts {
        // Check for legacy file (both encrypted and plaintext)
        for encrypted in [false, true] {
            let legacy_path = credential_file_path_legacy(config, &account.name, encrypted)?;

            if !legacy_path.exists() {
                continue;
            }

            let new_path = credential_file_path(config, &account.name, &account.agent, encrypted)?;

            // Skip if new path already exists
            if new_path.exists() {
                skipped.push((
                    account.name.clone(),
                    legacy_path.clone(),
                    "new path exists".to_string(),
                ));
                continue;
            }

            if dry_run {
                migrated.push((account.name.clone(), legacy_path.clone(), new_path.clone()));
            } else {
                // Create parent directory
                if let Some(parent) = new_path.parent() {
                    if let Err(e) = tokio::fs::create_dir_all(parent).await {
                        errors.push((
                            account.name.clone(),
                            format!("Failed to create directory: {}", e),
                        ));
                        continue;
                    }

                    // Set directory permissions
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        if let Ok(metadata) = tokio::fs::metadata(parent).await {
                            let mut perms = metadata.permissions();
                            perms.set_mode(0o700);
                            let _ = tokio::fs::set_permissions(parent, perms).await;
                        }
                    }
                }

                // Move the file
                match tokio::fs::rename(&legacy_path, &new_path).await {
                    Ok(()) => {
                        migrated.push((
                            account.name.clone(),
                            legacy_path.clone(),
                            new_path.clone(),
                        ));
                    }
                    Err(e) => {
                        errors.push((account.name.clone(), format!("Failed to move file: {}", e)));
                    }
                }
            }
        }
    }

    // Output results
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "dry_run": dry_run,
                "migrated": migrated.iter().map(|(name, from, to)| json!({
                    "account": name,
                    "from": from.display().to_string(),
                    "to": to.display().to_string()
                })).collect::<Vec<_>>(),
                "skipped": skipped.iter().map(|(name, path, reason)| json!({
                    "account": name,
                    "path": path.display().to_string(),
                    "reason": reason
                })).collect::<Vec<_>>(),
                "errors": errors.iter().map(|(name, err)| json!({
                    "account": name,
                    "error": err
                })).collect::<Vec<_>>()
            }))?
        );
    } else {
        if dry_run {
            println!("Dry run - no files will be moved\n");
        }

        if migrated.is_empty() && skipped.is_empty() && errors.is_empty() {
            println!("No legacy credentials found to migrate.");
            return Ok(());
        }

        if !migrated.is_empty() {
            let action = if dry_run { "Would migrate" } else { "Migrated" };
            println!("{} {} credential file(s):", action, migrated.len());
            for (name, from, to) in &migrated {
                println!(
                    "  {} {} -> {}",
                    name.as_str().green(),
                    from.display(),
                    to.display()
                );
            }
            println!();
        }

        if !skipped.is_empty() {
            println!("Skipped {} file(s):", skipped.len());
            for (name, path, reason) in &skipped {
                println!("  {} {} ({})", name, path.display(), reason);
            }
            println!();
        }

        if !errors.is_empty() {
            println!("Errors ({}):", errors.len());
            for (name, err) in &errors {
                println!("  {}: {}", name.as_str().red(), err);
            }
        }
    }

    Ok(())
}
