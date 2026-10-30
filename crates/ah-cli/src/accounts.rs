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

use ah_credentials::onboarding::{CollectorProbe, onboard_key_with};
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
    /// Add an account for a provider (`kimi`, `kimi-platform`, `zai`,
    /// `minimax`, …): the provider's preferred method, its fields, a live
    /// check, then storage.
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
    /// Rotate the active Claude login of one configuration directory to the
    /// least-spent account already in the store (AL38). Low-level: `--home`
    /// is required and has no default.
    Rotate(crate::accounts_rotate::RotateArgs),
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
    /// The provider: `kimi` (the Kimi Code membership), `kimi-platform`
    /// (the pay-as-you-go Kimi API Platform, also `moonshot`), `zai`/`glm`,
    /// `minimax`, ….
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
    /// Restrict the account to these repository classifications in the same
    /// step (`open-source`, `personal`, `proprietary`): the policy is written
    /// after the provider accepts the key and before it is stored. Needs
    /// --scope.
    #[arg(long, value_delimiter = ',', requires = "scope")]
    only: Vec<String>,
    /// The policy layer for --only: org, team, workspace, repo or user.
    /// Required with --only; there is no default.
    #[arg(long, requires = "only")]
    scope: Option<String>,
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
            AccountsCommand::Rotate(args) => args.run(config).await,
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

    // The non-secret fields from flags.
    let mut fields: BTreeMap<String, String> = BTreeMap::new();
    for field in &args.fields {
        let (name, value) = field
            .split_once('=')
            .with_context(|| format!("--field takes NAME=VALUE, got '{field}'"))?;
        fields.insert(name.trim().to_string(), value.to_string());
    }
    if let Some(group_id) = &args.group_id {
        fields.insert("group_id".into(), group_id.clone());
    }
    // The secret field of a key-shaped method: never from a flag, read only
    // once the method is known to want it.
    if let Some(method) = caps
        .onboarding_method(args.method.as_deref())
        .filter(|method| method.kind == OnboardingMethodKind::ApiKey)
    {
        for field in method.fields.iter().filter(|field| field.secret) {
            if fields.contains_key(&field.name) {
                bail!(
                    "{} is a secret: pass it with --key-stdin, --key-file or the prompt",
                    field.name
                );
            }
            let secret = read_secret(&args, &field.label, method.help_url.as_deref())?;
            fields.insert(field.name.clone(), secret);
        }
    }
    let submission = ah_rest_server::handlers::login::key_submission(
        &caps,
        args.method.as_deref(),
        args.label.as_deref(),
        fields,
        !args.no_probe,
        args.replace,
    )?;
    // The initial policy (OB4): resolve the layer before anything is probed,
    // so a scope that cannot be written is refused first.
    let policy = match &args.scope {
        Some(scope) => Some((
            scope.clone(),
            crate::policy::layer_path(scope)?,
            ah_config_types::account_policy::AccountRepoPolicy {
                allowed_classifications: Some(
                    args.only.iter().map(|class| class.trim().to_string()).collect(),
                ),
                ..Default::default()
            },
        )),
        None => None,
    };
    let policy_changed = std::sync::Mutex::new(None::<bool>);
    let write_policy = |token: &str| -> std::result::Result<(), String> {
        let Some((_, path, restriction)) = &policy else {
            return Ok(());
        };
        let changed = config_core::account_policy_store::set_policy(path, token, restriction)
            .map_err(|error| format!("{error:#}"))?;
        if let Ok(mut slot) = policy_changed.lock() {
            *slot = Some(changed);
        }
        Ok(())
    };

    let credentials = credentials_config_for(config)?;
    let outcome = onboard_key_with(
        &credentials,
        &submission,
        &CollectorProbe::new(),
        chrono::Utc::now().timestamp_millis(),
        Some(&write_policy),
    )
    .await?;
    let policy_view = policy.as_ref().map(|(scope, _, restriction)| {
        serde_json::json!({
            "scope": scope,
            "account": outcome.account_id,
            "allowedClassifications": restriction.allowed_classifications,
            "changed": policy_changed.lock().ok().and_then(|slot| *slot),
        })
    });
    if args.json {
        let mut view = serde_json::to_value(&outcome)?;
        if let (Some(object), Some(policy)) = (view.as_object_mut(), policy_view) {
            object.insert("policy".into(), policy);
        }
        writeln!(std::io::stdout(), "{view}")?;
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
        if let Some((scope, _, restriction)) = &policy {
            writeln!(
                std::io::stdout(),
                "restricted to {} repositories in the {scope} layer{}",
                restriction.allowed_classifications.clone().unwrap_or_default().join(", "),
                if scope == "user" {
                    " (this device only)"
                } else {
                    ""
                }
            )?;
        }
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
