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
    /// Refresh an account's credential by driving its provider-login adapter (M8).
    ///
    /// Runs the per-agent refresh adapter to mint a fresh credential, writes it
    /// through the normal registry path (the locally refreshed token becomes the
    /// authoritative copy), and — when the account is shared to a team — signs +
    /// re-wraps the new version (M7) and queues it for sync.
    ///
    /// With `--remote --executor <id>` (M9) the adapter runs on the named
    /// executor instead of locally; the user drives its login viewport through
    /// the WebUI remote desktop and the refreshed credential is captured from the
    /// executor, then signed by the authorized refresher and pushed to the vault.
    Refresh {
        /// Account name or alias
        account: String,
        /// Login flow to drive (`native` runs the agent's own login; `web`
        /// routes the browser through an Agent Harbor browser profile).
        #[arg(long, value_enum, default_value_t = ReauthMethod::Native)]
        mode: ReauthMethod,
        /// Agent Harbor browser profile used by the web flow
        #[arg(long, default_value = "default")]
        browser_profile: String,
        /// Maximum time to wait for the login flow
        #[arg(long, default_value_t = 1800)]
        timeout_seconds: u64,
        /// Passphrase for encrypted accounts (credential at-rest encryption)
        #[arg(long)]
        passphrase: Option<String>,
        /// Vault passphrase used to unlock for the shared-credential re-sign +
        /// re-wrap (falls back to AH_VAULT_PASSPHRASE / prompt). Only needed when
        /// the account is shared to a team.
        #[arg(long)]
        vault_passphrase: Option<String>,
        /// Run the refresh adapter on a remote executor and drive it through the
        /// WebUI remote desktop (M9). Requires `--executor`.
        #[arg(long)]
        remote: bool,
        /// The executor id to run the adapter on (with `--remote`).
        #[arg(long)]
        executor: Option<String>,
        /// Base URL of the executor's refresh surface (with `--remote`). Falls
        /// back to `AH_EXECUTOR_REFRESH_URL`.
        #[arg(long)]
        executor_url: Option<String>,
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
    /// Manage the vault's enrolled devices (M3)
    Device {
        #[command(subcommand)]
        command: DeviceCommands,
    },
    /// Inspect or change the vault's unlock method(s) (M5).
    ///
    /// Each method is an alternative wrapping of the UMK; several may be
    /// co-enrolled so any one unlocks the vault. `auto` selects the strongest
    /// available (passkey > os-keychain > tpm > password).
    UnlockMethod {
        #[command(subcommand)]
        command: UnlockMethodCommands,
    },
    /// Unlock the vault for this session via a co-enrolled backend (M5).
    ///
    /// With `--method auto` (default) the strongest available backend is used.
    /// The passwordless backends (os-keychain / passkey / tpm) need no prompt;
    /// `password` reads the passphrase from `--passphrase` / `AH_VAULT_PASSPHRASE`
    /// / an interactive prompt.
    Unlock {
        /// Which unlock method to use (auto|password|os-keychain|tpm|passkey).
        #[arg(long, default_value = "auto")]
        method: String,
        /// Passphrase (password method): flag → AH_VAULT_PASSPHRASE → prompt.
        #[arg(long)]
        passphrase: Option<String>,
        /// How long to keep the session unlocked (e.g. `15m`, `1h`). Advisory:
        /// the in-process session cache TTL; persistent agents re-unlock as
        /// needed.
        #[arg(long)]
        remember: Option<String>,
    },
    /// Lock the vault session (zeroize the cached UMK + keys) (M5).
    Lock,
    /// Share a credential with a team under authorized-refresher provenance (M7).
    ///
    /// Seals the account's credential into a team-shared object (DEK wrapped to
    /// the team's Team Key, so every member decrypts) and signs
    /// `(secret-id, version, ciphertext, timestamp)` with the authorized
    /// refresher's Ed25519 identity key. Members verify that signature before
    /// trusting a version. The default refresher is the sharer.
    Share {
        /// Account name or alias to share.
        account: String,
        /// The team to share with (must already exist; you must be a member).
        #[arg(long)]
        team: String,
        /// The authorized refresher member id (default: the sharer).
        #[arg(long)]
        refresher: Option<String>,
        /// Vault passphrase (falls back to AH_VAULT_PASSPHRASE / prompt).
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Stop sharing a credential with a team (M7): removes the shared object and
    /// its per-secret refresher override. The Team Key is untouched.
    Unshare {
        /// Account name or alias to unshare.
        account: String,
        /// The team to unshare from.
        #[arg(long)]
        team: String,
    },
    /// Sync the vault's credential objects with the platform (M4).
    ///
    /// With no direction flag, runs a full bidirectional sync (push then pull).
    /// `--push`/`--pull` restrict the direction; `--status` reports the local vs
    /// remote object versions without changing anything; `--dry-run` previews the
    /// actions a sync would take.
    Sync {
        /// Upload local objects only.
        #[arg(long, conflicts_with_all = ["pull", "status"])]
        push: bool,
        /// Download remote objects only.
        #[arg(long, conflicts_with_all = ["push", "status"])]
        pull: bool,
        /// Report local vs remote object versions; make no changes.
        #[arg(long, conflicts_with_all = ["push", "pull"])]
        status: bool,
        /// Preview the actions a sync would take without changing anything.
        #[arg(long)]
        dry_run: bool,
        /// Platform server (NAME from config or raw http(s) URL); defaults to the
        /// same resolution `ah login` uses.
        #[arg(long)]
        server: Option<String>,
        /// Vault passphrase (falls back to AH_VAULT_PASSPHRASE / prompt) used to
        /// unlock the vault so pulled objects can be decrypted/verified.
        #[arg(long)]
        passphrase: Option<String>,
    },
}

/// `ah credentials device …` — vault device management (milestone M3).
#[derive(Debug, Clone, Subcommand)]
pub enum DeviceCommands {
    /// List the enrolled devices for this vault
    List,
    /// Rename an enrolled device (metadata only)
    Rename {
        /// Device id (as shown by `list`)
        id: String,
        /// New human-readable name
        name: String,
    },
    /// Revoke an enrolled device. This drops the device's wrapped UMK AND
    /// rotates the UMK (re-wrapping every secret + the remaining devices), so a
    /// passphrase is required to re-derive the unlock key.
    Revoke {
        /// Device id (as shown by `list`)
        id: String,
        /// Vault passphrase (falls back to AH_VAULT_PASSPHRASE / prompt)
        #[arg(long)]
        passphrase: Option<String>,
    },
}

/// `ah credentials unlock-method …` — manage the co-enrolled unlock backends
/// (milestone M5).
#[derive(Debug, Clone, Subcommand)]
pub enum UnlockMethodCommands {
    /// Show the enrolled unlock methods + the recommended `auto` selection on
    /// this host.
    Show,
    /// Enroll (or re-enroll) an additional unlock backend, or record `auto`/
    /// `password` as the preferred method. Co-enrolling `passkey` requires a
    /// non-hardware fallback (the passphrase path) to remain enrolled.
    Set {
        /// Method to set/enroll (auto|password|os-keychain|tpm|passkey).
        method: String,
        /// Vault passphrase (needed to unlock so the UMK can be re-wrapped to
        /// the new backend). Flag → AH_VAULT_PASSPHRASE → prompt.
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Rotate a backend's wrapping key (mint a fresh RUK for the keystore/TPM,
    /// or a fresh PRF salt for passkey) and re-wrap the UMK under it.
    Rotate {
        /// Method to rotate (os-keychain|tpm|passkey).
        method: String,
        /// Vault passphrase to unlock for the re-wrap.
        #[arg(long)]
        passphrase: Option<String>,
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

impl From<ReauthMethod> for crate::credentials::refresh_adapter::RefreshMode {
    fn from(m: ReauthMethod) -> Self {
        match m {
            ReauthMethod::Native => Self::Native,
            ReauthMethod::Web => Self::Web,
        }
    }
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
                    self.json,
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
            CredentialCommands::Refresh {
                account,
                mode,
                browser_profile,
                timeout_seconds,
                passphrase,
                vault_passphrase,
                remote,
                executor,
                executor_url,
            } => {
                if remote {
                    let executor_id = executor
                        .ok_or_else(|| anyhow::anyhow!("--remote requires --executor <id>"))?;
                    let base_url = executor_url
                        .or_else(|| std::env::var("AH_EXECUTOR_REFRESH_URL").ok())
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "--remote requires --executor-url or AH_EXECUTOR_REFRESH_URL"
                            )
                        })?;
                    let bearer = std::env::var("AH_PLATFORM_TOKEN").ok();
                    let endpoint = crate::credentials::remote_refresh::HttpExecutorEndpoint::new(
                        executor_id.clone(),
                        base_url,
                        bearer,
                    );
                    crate::credentials::remote_refresh::run_remote_refresh(
                        &credentials_config,
                        &endpoint,
                        &account,
                        &executor_id,
                        mode.into(),
                        passphrase.as_deref(),
                        vault_passphrase.as_deref(),
                        self.json,
                    )
                    .await
                } else {
                    crate::credentials::refresh::run_refresh(
                        &credentials_config,
                        &account,
                        mode.into(),
                        &browser_profile,
                        timeout_seconds,
                        passphrase.as_deref(),
                        vault_passphrase.as_deref(),
                        self.json,
                    )
                    .await
                }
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
            CredentialCommands::Device { command } => {
                run_device_command(&credentials_config, command, self.json)
            }
            CredentialCommands::Sync {
                push,
                pull,
                status,
                dry_run,
                server,
                passphrase,
            } => {
                crate::credentials::sync::run_sync_command(
                    config,
                    &credentials_config,
                    crate::credentials::sync::SyncArgs {
                        push,
                        pull,
                        status,
                        dry_run,
                        server,
                        passphrase,
                        json: self.json,
                    },
                )
                .await
            }
            CredentialCommands::UnlockMethod { command } => {
                run_unlock_method_command(&credentials_config, command, self.json)
            }
            CredentialCommands::Unlock {
                method,
                passphrase,
                remember,
            } => run_unlock_command(
                &credentials_config,
                &method,
                passphrase,
                remember,
                self.json,
            ),
            CredentialCommands::Lock => run_lock_command(&credentials_config, self.json),
            CredentialCommands::Share {
                account,
                team,
                refresher,
                passphrase,
            } => {
                crate::credentials::share::run_share(
                    &credentials_config,
                    &account,
                    &team,
                    refresher.as_deref(),
                    passphrase,
                    self.json,
                )
                .await
            }
            CredentialCommands::Unshare { account, team } => {
                crate::credentials::share::run_unshare(
                    &credentials_config,
                    &account,
                    &team,
                    self.json,
                )
                .await
            }
        }
    }
}

/// Open the local vault, erroring out if no vault is enrolled on this host.
fn open_vault(config: &CredentialsConfig) -> Result<ah_vault::Vault> {
    let credentials_dir = config
        .storage_dir()
        .map_err(|e| anyhow::anyhow!("resolve credentials storage dir: {e}"))?;
    let vault = ah_vault::Vault::open(&credentials_dir);
    if !vault.is_initialized() {
        anyhow::bail!(
            "no vault on this device (run `ah login` first); unlock management requires an enrolled vault"
        );
    }
    Ok(vault)
}

/// `ah credentials unlock-method show|set|rotate`.
fn run_unlock_method_command(
    config: &CredentialsConfig,
    command: UnlockMethodCommands,
    json: bool,
) -> Result<()> {
    use ah_vault::{CapabilityProbe, RealCapabilityProbe, UnlockMethod};

    let mut vault = open_vault(config)?;

    match command {
        UnlockMethodCommands::Show => {
            let cfg = vault.read_unlock_config()?;
            let methods = cfg.all_methods();
            let caps = RealCapabilityProbe.probe();
            let resolved = UnlockMethod::Auto.resolve_auto(&caps);
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "preferred": cfg.preferred.as_str(),
                        "enrolled": methods.iter().map(|m| m.as_str()).collect::<Vec<_>>(),
                        "auto_resolves_to": resolved.as_str(),
                        "capabilities": {
                            "passkey": caps.passkey,
                            "os_keychain": caps.os_keychain,
                            "tpm": caps.tpm,
                            "password": caps.password,
                        }
                    }))?
                );
            } else {
                println!(
                    "Preferred unlock method: {}",
                    cfg.preferred.as_str().green()
                );
                println!(
                    "Enrolled methods: {}",
                    methods.iter().map(|m| m.as_str()).collect::<Vec<_>>().join(", ")
                );
                println!(
                    "`auto` resolves to: {} on this host",
                    resolved.as_str().green()
                );
            }
            Ok(())
        }
        UnlockMethodCommands::Set { method, passphrase } => {
            let m = UnlockMethod::parse(&method)
                .map_err(|e| anyhow::anyhow!("invalid --method: {e}"))?;
            match m {
                UnlockMethod::Auto | UnlockMethod::Password => {
                    vault.set_preferred_unlock_method(m)?;
                    report_set(m, json, "preferred")
                }
                UnlockMethod::OsKeychain => {
                    let pass = resolve_vault_passphrase(passphrase)?;
                    vault.unlock(&pass)?;
                    #[cfg(feature = "vault-os-keychain")]
                    ah_vault::install_native_keystore()?;
                    vault.enroll_os_keychain()?;
                    vault.set_preferred_unlock_method(m)?;
                    report_set(m, json, "enrolled")
                }
                UnlockMethod::Tpm => {
                    anyhow::bail!(
                        "TPM enrollment requires a build with the ah-vault `tpm` feature and a reachable TPM; not available in this CLI build"
                    )
                }
                UnlockMethod::Passkey => {
                    anyhow::bail!(
                        "passkey-PRF enrollment requires an interactive WebAuthn authenticator, which this CLI build does not yet drive; co-enroll via the library API"
                    )
                }
            }
        }
        UnlockMethodCommands::Rotate { method, passphrase } => {
            let m = UnlockMethod::parse(&method)
                .map_err(|e| anyhow::anyhow!("invalid --method: {e}"))?;
            match m {
                UnlockMethod::OsKeychain => {
                    let pass = resolve_vault_passphrase(passphrase)?;
                    vault.unlock(&pass)?;
                    #[cfg(feature = "vault-os-keychain")]
                    ah_vault::install_native_keystore()?;
                    // Re-enrolling mints a fresh RUK and re-wraps (rotation).
                    vault.enroll_os_keychain()?;
                    report_set(m, json, "rotated")
                }
                _ => anyhow::bail!(
                    "rotate is only wired for os-keychain in this CLI build (tpm/passkey need hardware-driven enrollment)"
                ),
            }
        }
    }
}

fn report_set(method: ah_vault::UnlockMethod, json: bool, action: &str) -> Result<()> {
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "action": action, "method": method.as_str() }))?
        );
    } else {
        println!("{action} unlock method: {}", method.as_str().green());
    }
    Ok(())
}

/// `ah credentials unlock [--method <m>] [--remember <dur>]`.
fn run_unlock_command(
    config: &CredentialsConfig,
    method: &str,
    passphrase: Option<String>,
    remember: Option<String>,
    json: bool,
) -> Result<()> {
    use ah_vault::{CapabilityProbe, RealCapabilityProbe, UnlockMethod};

    let credentials_dir = config
        .storage_dir()
        .map_err(|e| anyhow::anyhow!("resolve credentials storage dir: {e}"))?;

    let ttl = match remember.as_deref() {
        Some(s) => Some(parse_duration(s)?),
        None => None,
    };
    let mut vault = match ttl {
        Some(d) => ah_vault::Vault::open_with_ttl(&credentials_dir, d),
        None => ah_vault::Vault::open(&credentials_dir),
    };
    if !vault.is_initialized() {
        anyhow::bail!("no vault on this device (run `ah login` first)");
    }

    let requested =
        UnlockMethod::parse(method).map_err(|e| anyhow::anyhow!("invalid --method: {e}"))?;
    let caps = RealCapabilityProbe.probe();
    let resolved = requested.resolve_auto(&caps);

    match resolved {
        UnlockMethod::Password => {
            let pass = resolve_vault_passphrase(passphrase)?;
            vault.unlock(&pass)?;
        }
        UnlockMethod::OsKeychain => {
            #[cfg(feature = "vault-os-keychain")]
            ah_vault::install_native_keystore()?;
            vault.unlock_with_method(UnlockMethod::OsKeychain, None)?;
        }
        UnlockMethod::Tpm => {
            vault.unlock_with_method(UnlockMethod::Tpm, None)?;
        }
        UnlockMethod::Passkey => {
            anyhow::bail!(
                "passkey unlock requires an interactive WebAuthn authenticator not driven by this CLI build"
            );
        }
        UnlockMethod::Auto => {
            // `resolve_auto` never returns `Auto`; treat defensively rather than
            // panicking.
            anyhow::bail!("internal: auto unlock method did not resolve to a concrete backend");
        }
    }

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "unlocked": true,
                "method": resolved.as_str(),
                "remember": remember,
            }))?
        );
    } else {
        println!("Vault unlocked via {}.", resolved.as_str().green());
    }
    Ok(())
}

/// `ah credentials lock`.
///
/// The unlock session lives in the in-process [`ah_vault::SessionCache`]; a CLI
/// invocation does not share that cache across processes, so `lock` is primarily
/// meaningful for long-lived embeddings. We surface it for surface-completeness
/// and to confirm no vault is left unlocked in this process.
fn run_lock_command(config: &CredentialsConfig, json: bool) -> Result<()> {
    let mut vault = open_vault(config)?;
    vault.lock();
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "locked": true }))?
        );
    } else {
        println!("Vault session locked.");
    }
    Ok(())
}

/// Parse a coarse duration like `15m`, `1h`, `30s`, or a bare number of seconds.
fn parse_duration(s: &str) -> Result<std::time::Duration> {
    let s = s.trim();
    let (num, mult) = if let Some(p) = s.strip_suffix('h') {
        (p, 3600)
    } else if let Some(p) = s.strip_suffix('m') {
        (p, 60)
    } else if let Some(p) = s.strip_suffix('s') {
        (p, 1)
    } else {
        (s, 1)
    };
    let n: u64 = num
        .trim()
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid --remember duration: {s} (try 15m, 1h, 30s)"))?;
    Ok(std::time::Duration::from_secs(n * mult))
}

/// Dispatch `ah credentials device …` against the local vault.
fn run_device_command(
    config: &CredentialsConfig,
    command: DeviceCommands,
    json: bool,
) -> Result<()> {
    let credentials_dir = config
        .storage_dir()
        .map_err(|e| anyhow::anyhow!("resolve credentials storage dir: {e}"))?;
    let mut vault = ah_vault::Vault::open(&credentials_dir);

    if !vault.is_initialized() {
        anyhow::bail!(
            "no vault on this device (run `ah login` first); device management requires an enrolled vault"
        );
    }

    match command {
        DeviceCommands::List => {
            let roster = vault.read_devices()?;
            let this_id = vault.read_this_device().ok().map(|d| d.id);
            if json {
                let devices: Vec<_> = roster
                    .devices
                    .iter()
                    .map(|d| {
                        let fp = d.fingerprint();
                        json!({
                            "id": d.id,
                            "name": d.name,
                            "this_device": Some(&d.id) == this_id.as_ref(),
                            "fingerprint": fp.short,
                            "fingerprint_phrase": fp.phrase,
                        })
                    })
                    .collect();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "umk_epoch": roster.umk_epoch,
                        "devices": devices,
                    }))?
                );
            } else if roster.devices.is_empty() {
                println!("No enrolled devices.");
            } else {
                println!("Enrolled devices (UMK epoch {}):", roster.umk_epoch);
                for d in &roster.devices {
                    let marker = if Some(&d.id) == this_id.as_ref() {
                        " (this device)"
                    } else {
                        ""
                    };
                    println!(
                        "  {} {}{}  fp:{}",
                        d.id.as_str().green(),
                        d.name,
                        marker,
                        d.fingerprint().short
                    );
                }
            }
            Ok(())
        }
        DeviceCommands::Rename { id, name } => {
            vault.rename_device(&id, &name)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({ "renamed": id, "name": name }))?
                );
            } else {
                println!("Renamed device {} to {}", id.as_str().green(), name);
            }
            Ok(())
        }
        DeviceCommands::Revoke { id, passphrase } => {
            // Revocation rotates the UMK, which needs the passphrase to
            // re-derive the Root Unlock Key. Unlock first, then revoke.
            let passphrase = resolve_vault_passphrase(passphrase)?;
            vault.unlock(&passphrase)?;
            vault.revoke_device(&id)?;
            let roster = vault.read_devices()?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "revoked": id,
                        "umk_epoch": roster.umk_epoch,
                        "remaining_devices": roster.devices.len(),
                    }))?
                );
            } else {
                println!(
                    "Revoked device {} and rotated the UMK (epoch {}, {} device(s) remain).",
                    id.as_str().green(),
                    roster.umk_epoch,
                    roster.devices.len()
                );
            }
            Ok(())
        }
    }
}

/// Resolve the vault passphrase for a revocation: explicit flag →
/// `AH_VAULT_PASSPHRASE` → interactive prompt.
fn resolve_vault_passphrase(provided: Option<String>) -> Result<String> {
    if let Some(p) = provided {
        return Ok(p);
    }
    if let Ok(v) = std::env::var("AH_VAULT_PASSPHRASE") {
        if !v.is_empty() {
            return Ok(v);
        }
    }
    eprint!("Vault passphrase: ");
    std::io::stderr().flush()?;
    let mut buf = String::new();
    std::io::stdin().read_line(&mut buf)?;
    Ok(buf.trim_end_matches(['\n', '\r']).to_string())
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
                    "browser_profile": if method == ReauthMethod::Web { Some(browser_profile) } else { None }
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

fn print_add_output(account: &ah_credentials::Account, path: &std::path::Path, imported: bool) {
    let action = if imported { "Imported" } else { "Stored" };
    println!(
        "{} credentials for {} at {}",
        action,
        account.name.as_str().green(),
        path.display()
    );
}
