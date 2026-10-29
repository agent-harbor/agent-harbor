// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah accounts`: the one front door for adding a provider account
//! (`specs/Account-Onboarding.md` §"CLI: `ah accounts`", milestone OB3).
//!
//! A thin renderer of the per-provider capability descriptor
//! (`ah_rest_server::handlers::login::login_capabilities_for`, the same
//! function `GET /api/v1/login-capabilities/{provider}` serves, so the CLI and
//! the WebUI cannot disagree about a provider's auth). The work happens in
//! [`ah_credentials::onboarding`] (probe, then seal); `ah credentials` stays the
//! lower-level mechanism, and `remove` is its remove path.
//!
//! Secrets never travel on the command line: a key is typed without echo, or
//! read from stdin (`--key-stdin`) or a file (`--key-file`).

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::path::PathBuf;

use ah_credentials::onboarding::{CollectorProbe, KeyPlan, KeySubmission, onboard_key};
use ah_credentials::registry::AccountRegistry;
use ah_rest_api_contract::OnboardingMethodKind;
use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};

use crate::config::ConfigResult;
use crate::credentials::commands::credentials_config_for;

/// `ah accounts`.
#[derive(Args, Debug)]
pub struct AccountsArgs {
    #[command(subcommand)]
    command: AccountsCommand,
}

#[derive(Subcommand, Debug)]
enum AccountsCommand {
    /// Add an account for a provider (`kimi`, `zai`, `minimax`, …): the
    /// provider's preferred method, its fields, a live check, then storage.
    Add(AddArgs),
    /// List the accounts on this device.
    List {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show one account.
    Show {
        /// The account label, alias, or `<agent>:<label>`.
        label: String,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Remove an account (as `ah credentials remove`).
    Remove {
        /// The account label, alias, or `<agent>:<label>`.
        label: String,
        /// Remove even when revoking its login mailbox fails.
        #[arg(long)]
        force: bool,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Args, Debug)]
struct AddArgs {
    /// The provider (`kimi`, `zai`/`glm`, `minimax`, …).
    provider: String,
    /// The account label (a policy key: keep it stable). Defaults to the
    /// provider.
    #[arg(long)]
    label: Option<String>,
    /// The method, when not the provider's preferred one (`api-key`, …).
    #[arg(long)]
    method: Option<String>,
    /// Read the API key from stdin (one line).
    #[arg(long, conflicts_with = "key_file")]
    key_stdin: bool,
    /// Read the API key from a file.
    #[arg(long)]
    key_file: Option<PathBuf>,
    /// MiniMax's Group ID (the companion its key needs).
    #[arg(long)]
    group_id: Option<String>,
    /// Another non-secret field the provider's method declares, as
    /// `name=value`.
    #[arg(long = "field", value_name = "NAME=VALUE")]
    fields: Vec<String>,
    /// Store without checking the key with the provider (offline); it is
    /// verified on first use.
    #[arg(long)]
    no_probe: bool,
    /// Replace a different key already stored under the label.
    #[arg(long)]
    replace: bool,
    /// Print one JSON object and nothing else on stdout.
    #[arg(long)]
    json: bool,
}

impl AccountsArgs {
    /// Run the command.
    pub async fn run(self, config: &ConfigResult) -> Result<()> {
        match self.command {
            AccountsCommand::Add(args) => add(config, args).await,
            AccountsCommand::List { json } => list(config, json).await,
            AccountsCommand::Show { label, json } => show(config, &label, json).await,
            AccountsCommand::Remove { label, force, json } => {
                let credentials = credentials_config_for(config)?;
                crate::credentials::commands::remove_account_revoking_first(
                    config,
                    &credentials,
                    &label,
                    force,
                    json,
                )
                .await
            }
        }
    }
}

async fn add(config: &ConfigResult, args: AddArgs) -> Result<()> {
    let caps = ah_rest_server::handlers::login::login_capabilities_for(&args.provider);
    let Some(method) = caps.onboarding_method(args.method.as_deref()).cloned() else {
        match &args.method {
            Some(wanted) => bail!("{} offers no `{wanted}` method", caps.display_name),
            None => bail!(
                "Agent Harbor has no onboarding method for '{}' yet{}",
                args.provider,
                caps.notice.map(|notice| format!(": {notice}")).unwrap_or_default()
            ),
        }
    };
    let plan = KeyPlan::from_provider(&caps.provider);
    let (OnboardingMethodKind::ApiKey, Some(plan)) = (method.kind, plan) else {
        // Login-shaped methods are the existing acquisition flows.
        bail!(
            "{} is added with `{}` here; use `ah credentials add` / `ah credentials import` for \
             it until `ah accounts add` drives that method",
            caps.display_name,
            method.label
        );
    };

    // Exactly the descriptor's fields: the secret key, then companions.
    let mut companions = BTreeMap::new();
    let mut extra: BTreeMap<String, String> = BTreeMap::new();
    for field in &args.fields {
        let (name, value) = field
            .split_once('=')
            .with_context(|| format!("--field takes NAME=VALUE, got '{field}'"))?;
        extra.insert(name.trim().to_string(), value.to_string());
    }
    if let Some(group_id) = &args.group_id {
        extra.insert("group_id".into(), group_id.clone());
    }
    let mut api_key = None;
    for field in &method.fields {
        if field.secret {
            if extra.contains_key(&field.name) {
                bail!(
                    "{} is a secret: pass it with --key-stdin, --key-file or the prompt",
                    field.name
                );
            }
            api_key = Some(read_secret(
                &args,
                &field.label,
                method.help_url.as_deref(),
            )?);
        } else if let Some(value) = extra.remove(&field.name) {
            companions.insert(field.name.clone(), value);
        }
    }
    if let Some(unknown) = extra.keys().next() {
        bail!("{} has no field '{unknown}'", caps.display_name);
    }

    let submission = KeySubmission {
        plan,
        label: args.label.clone().unwrap_or_else(|| caps.provider.clone()),
        api_key: api_key.unwrap_or_default(),
        companions,
        probe: !args.no_probe,
        replace: args.replace,
    };
    let credentials = credentials_config_for(config)?;
    let outcome = onboard_key(
        &credentials,
        &submission,
        &CollectorProbe::new(),
        chrono::Utc::now().timestamp_millis(),
    )
    .await?;
    if args.json {
        writeln!(std::io::stdout(), "{}", serde_json::to_string(&outcome)?)?;
    } else {
        let checked = match &outcome.probe {
            ah_credentials::onboarding::ProbeStatus::Verified {
                limits_known: true, ..
            } => "checked with the provider",
            ah_credentials::onboarding::ProbeStatus::Verified { .. } => {
                "checked with the provider (limits not readable yet)"
            }
            ah_credentials::onboarding::ProbeStatus::Unverified => "stored unverified (--no-probe)",
            ah_credentials::onboarding::ProbeStatus::Unchanged => "already stored; nothing changed",
        };
        writeln!(
            std::io::stdout(),
            "{} account '{}' ({}): {checked}",
            caps.display_name,
            outcome.label,
            outcome.account_id
        )?;
    }
    Ok(())
}

/// The secret field: `--key-file`, `--key-stdin`, or a no-echo prompt.
fn read_secret(args: &AddArgs, label: &str, help_url: Option<&str>) -> Result<String> {
    if let Some(path) = &args.key_file {
        // The read error is kept, the file content never quoted.
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("read the key file {}", path.display()))?;
        return Ok(text.trim().to_string());
    }
    if args.key_stdin {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text).context("read the key from stdin")?;
        return Ok(text.trim().to_string());
    }
    let hint = help_url.map(|url| format!(" (from {url})")).unwrap_or_default();
    crate::credentials::amp::read_secret_on_terminal(
        &format!("{label}{hint}, not shown: "),
        "pass the key with --key-stdin or --key-file, or run the command on a terminal to type it",
    )
}

/// One account as `list` and `show` print it: identifiers and state only.
fn account_view(account: &ah_credentials::types::Account) -> serde_json::Value {
    serde_json::json!({
        "label": account.name,
        "agent": account.agent.cli_arg(),
        "accountId": format!("{}:{}", account.agent.cli_arg(), account.name),
        "aliases": account.aliases,
        "status": format!("{:?}", account.status).to_ascii_lowercase(),
        "credentialKind": account.credential_kind.map(|kind| kind.as_str()),
    })
}

async fn list(config: &ConfigResult, json: bool) -> Result<()> {
    let registry = AccountRegistry::new(credentials_config_for(config)?);
    registry.load().await?;
    let views: Vec<_> = registry.all_accounts().await.iter().map(account_view).collect();
    if json {
        writeln!(std::io::stdout(), "{}", serde_json::to_string(&views)?)?;
    } else if views.is_empty() {
        writeln!(
            std::io::stdout(),
            "No accounts. Add one with `ah accounts add <provider>`."
        )?;
    } else {
        for view in &views {
            writeln!(
                std::io::stdout(),
                "{:<32} {:<10} {}",
                view["accountId"].as_str().unwrap_or_default(),
                view["status"].as_str().unwrap_or_default(),
                view["credentialKind"].as_str().unwrap_or("-")
            )?;
        }
    }
    Ok(())
}

async fn show(config: &ConfigResult, label: &str, json: bool) -> Result<()> {
    let registry = AccountRegistry::new(credentials_config_for(config)?);
    registry.load().await?;
    let account = match label.split_once(':') {
        Some((agent, name)) => registry
            .all_accounts()
            .await
            .into_iter()
            .find(|account| account.agent.cli_arg() == agent && account.name == name),
        None => registry.find_account(label).await,
    }
    .with_context(|| format!("no account '{label}'"))?;
    let view = account_view(&account);
    if json {
        writeln!(std::io::stdout(), "{}", serde_json::to_string(&view)?)?;
    } else {
        writeln!(
            std::io::stdout(),
            "{}",
            serde_json::to_string_pretty(&view)?
        )?;
    }
    Ok(())
}
