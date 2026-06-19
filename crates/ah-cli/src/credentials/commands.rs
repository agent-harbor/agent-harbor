// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLI surface for credentials management commands (milestone M4).
#![allow(clippy::disallowed_methods)] // CLI is allowed to print to stdout/stderr

use crate::config::{self, ConfigResult};
use ah_agents::{
    AcquisitionOptions, CredentialAcquirer, claude::ClaudeAgent, codex::CodexAgent,
    cursor::CursorAgent, gemini::GeminiAgent,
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
use std::path::PathBuf;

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
        /// Emit JSON instead of human output
        #[arg(long)]
        json: bool,
        /// Verification workflow to use
        #[arg(long, value_enum, default_value_t = ReauthMethod::Native)]
        method: ReauthMethod,
        /// Agent Harbor browser profile used by the web workflow
        #[arg(long, default_value = "default")]
        browser_profile: String,
        /// Maximum time to wait for the web verification flow
        #[arg(long, default_value_t = 1800)]
        timeout_seconds: u64,
    },
    /// Refresh browser-backed usage telemetry for stored accounts
    #[command(name = "refresh-usage")]
    RefreshUsage {
        /// Optional account name or alias to refresh
        account: Option<String>,
        /// Run one refresh pass and exit
        #[arg(long)]
        once: bool,
        /// UsageRecord fixture JSON for deterministic tests
        #[arg(long, hide = true)]
        fixture_json: Option<PathBuf>,
        /// Emit JSON instead of human output
        #[arg(long)]
        json: bool,
    },
    /// Re-authenticate an account by re-running acquisition
    Reauth {
        /// Account name or alias
        account: String,
        /// Passphrase for encrypted accounts
        #[arg(long)]
        passphrase: Option<String>,
        /// Re-authentication workflow to use
        #[arg(long, value_enum, default_value_t = ReauthMethod::Native)]
        method: ReauthMethod,
        /// Agent Harbor browser profile used by the web workflow
        #[arg(long, default_value = "default")]
        browser_profile: String,
        /// Maximum time to wait for the login flow
        #[arg(long, default_value_t = 1800)]
        timeout_seconds: u64,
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
}

#[derive(Debug, Clone, ValueEnum)]
pub enum AgentKind {
    Codex,
    Claude,
    Cursor,
    Gemini,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ReauthMethod {
    /// Run the agent's native login flow as before
    Native,
    /// Route browser-based login through an Agent Harbor browser profile
    Web,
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
                json,
                method,
                browser_profile,
                timeout_seconds,
            } => {
                verify_account(
                    &credentials_config,
                    &account,
                    passphrase.as_deref(),
                    method,
                    &browser_profile,
                    timeout_seconds,
                    self.json || json,
                )
                .await
            }
            CredentialCommands::RefreshUsage {
                account,
                once,
                fixture_json,
                json,
            } => {
                crate::credentials::usage_refresh::run_refresh_usage_command(
                    &credentials_config,
                    account.as_deref(),
                    once,
                    fixture_json.as_deref(),
                    self.json || json,
                )
                .await
            }
            CredentialCommands::Reauth {
                account,
                passphrase,
                method,
                browser_profile,
                timeout_seconds,
            } => {
                reauth_account(
                    &credentials_config,
                    &account,
                    passphrase.as_deref(),
                    method,
                    &browser_profile,
                    timeout_seconds,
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
        AgentKind::Gemini => {
            acquire(
                &GeminiAgent::new(),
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
    let opts = AcquisitionOptions::with_temp_root(config.temp_dir()?);
    acquire_with_options(acquirer, account_name, encrypted, passphrase, config, opts).await
}

async fn acquire_with_options<A: CredentialAcquirer>(
    acquirer: &A,
    account_name: &str,
    encrypted: bool,
    passphrase: Option<&str>,
    config: &CredentialsConfig,
    opts: AcquisitionOptions,
) -> Result<crate::credentials::StoredAcquisition> {
    let service = crate::credentials::AcquisitionService::new(config.clone());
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
        AgentKind::Gemini => ah_credentials::AgentSoftware::Gemini,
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
        AgentKind::Gemini => {
            let agent = GeminiAgent::new();
            let creds = agent.read_system_credentials().await.map_err(|e| {
                anyhow::anyhow!(
                    "Failed to read Gemini credentials from system: {}\n\
                     Hint: Ensure you are logged in via 'gemini' using Sign in with Google.",
                    e
                )
            })?;
            (creds, ah_credentials::AgentSoftware::Gemini)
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

    // Remove credential files (both enc/plain variants if present)
    for encrypted in [true, false] {
        let path = credential_file_path(config, &target.name, &target.agent, encrypted)?;
        if path.exists() {
            let _ = tokio::fs::remove_file(&path).await;
        }
        // Try to remove account directory if empty
        if let Some(parent) = path.parent() {
            let _ = tokio::fs::remove_dir(parent).await; // Only succeeds if empty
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
    method: ReauthMethod,
    browser_profile: &str,
    timeout_seconds: u64,
    json: bool,
) -> Result<()> {
    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;

    let mut account = registry
        .find_account(identifier)
        .await
        .ok_or_else(|| anyhow::anyhow!("Account '{}' not found", identifier))?;

    if method == ReauthMethod::Web {
        crate::credentials::web_reauth::build_web_acquisition_options(
            config,
            &account.name,
            account.agent,
            browser_profile,
            timeout_seconds,
        )?;
    }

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
                    "status": "active",
                    "method": format!("{:?}", method),
                    "browser_profile": if method == ReauthMethod::Web { Some(browser_profile) } else { None },
                    "usage": usage_observation_json(&account)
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
    method: ReauthMethod,
    browser_profile: &str,
    timeout_seconds: u64,
    json: bool,
) -> Result<()> {
    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;

    let existing = registry
        .find_account(identifier)
        .await
        .ok_or_else(|| anyhow::anyhow!("Account '{}' not found", identifier))?;

    let web_options = match method {
        ReauthMethod::Native => None,
        ReauthMethod::Web => Some(
            crate::credentials::web_reauth::build_web_acquisition_options(
                config,
                &existing.name,
                existing.agent,
                browser_profile,
                timeout_seconds,
            )?,
        ),
    };

    let acq = match existing.agent {
        AgentSoftware::Codex => {
            acquire_reauth(
                &CodexAgent::new(),
                &existing.name,
                existing.encrypted,
                passphrase,
                config,
                web_options.clone(),
            )
            .await?
        }
        AgentSoftware::Claude => {
            acquire_reauth(
                &ClaudeAgent::new(),
                &existing.name,
                existing.encrypted,
                passphrase,
                config,
                web_options.clone(),
            )
            .await?
        }
        AgentSoftware::CursorCli => {
            acquire_reauth(
                &CursorAgent::new(),
                &existing.name,
                existing.encrypted,
                passphrase,
                config,
                web_options.clone(),
            )
            .await?
        }
        AgentSoftware::Gemini => {
            acquire_reauth(
                &GeminiAgent::new(),
                &existing.name,
                existing.encrypted,
                passphrase,
                config,
                web_options.clone(),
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
    if method == ReauthMethod::Web {
        updated.browser_profile = Some(browser_profile.to_string());
    }

    registry.remove_account(&existing.name).await?;
    registry.add_account(updated.clone()).await?;
    registry.save().await?;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "account": updated.name,
                "status": format!("{:?}", updated.status),
                "method": format!("{:?}", method),
                "browser_profile": if method == ReauthMethod::Web { Some(browser_profile) } else { None }
            }))?
        );
    } else {
        if method == ReauthMethod::Web {
            println!(
                "Re-authenticated {} via browser profile {}",
                updated.name.as_str().green(),
                browser_profile.green()
            );
        } else {
            println!("Re-authenticated {}", updated.name.as_str().green());
        }
    }
    Ok(())
}

async fn acquire_reauth<A: CredentialAcquirer>(
    acquirer: &A,
    account_name: &str,
    encrypted: bool,
    passphrase: Option<&str>,
    config: &CredentialsConfig,
    options: Option<AcquisitionOptions>,
) -> Result<crate::credentials::StoredAcquisition> {
    match options {
        Some(opts) => {
            acquire_with_options(acquirer, account_name, encrypted, passphrase, config, opts).await
        }
        None => acquire(acquirer, account_name, encrypted, passphrase, config).await,
    }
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

    // Remove plaintext file now that an encrypted version has been written
    let plain = credential_file_path(config, &account.name, &account.agent, false)?;
    if plain.exists() {
        let _ = tokio::fs::remove_file(&plain).await;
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

    // Remove encrypted file now that a plaintext version has been written
    let enc = credential_file_path(config, &account.name, &account.agent, true)?;
    if enc.exists() {
        let _ = tokio::fs::remove_file(&enc).await;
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

fn usage_observation_json(account: &ah_credentials::Account) -> serde_json::Value {
    let Some(rate_limits) = account.telemetry.rate_limits.as_ref() else {
        return serde_json::Value::Null;
    };
    json!({
        "messages_used": rate_limits.requests_used(),
        "messages_limit": rate_limits.requests_limit,
        "requests_used": rate_limits.requests_used(),
        "requests_remaining": rate_limits.requests_remaining,
        "requests_limit": rate_limits.requests_limit,
        "window_seconds": rate_limits.window_seconds,
        "window_reset_at": rate_limits.reset_at.map(|value| value.to_rfc3339()),
        "observed_at": rate_limits.observed_at.to_rfc3339(),
        "usage_percent": rate_limits.usage_percent,
    })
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
