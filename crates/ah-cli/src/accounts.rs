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
use std::io::{IsTerminal as _, Read as _, Write as _};
use std::path::PathBuf;

use ah_credentials::onboarding::{CollectorProbe, onboard_key_with};
use ah_credentials::registry::AccountRegistry;
use ah_rest_api_contract::OnboardingMethodKind;
use ah_rest_server::handlers::login::SubmissionPlan;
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
    /// Take an account out of use with a recorded reason (`--reason`,
    /// `--detail`): the standing every device and the hub read. Deletes no
    /// credential and logs no session out.
    Disable(crate::credentials::standing_cmd::DisableArgs),
    /// Put an account back in use, clearing its recorded reason. Refused
    /// over a live automatic read of the provider unless `--force`.
    Enable(crate::credentials::standing_cmd::EnableArgs),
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
    /// Read the API key (or, for `--method setup-token`, a token already
    /// minted by `claude setup-token`) from stdin (one line).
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
    /// Claude Code binary for the setup-token method (`claude setup-token`).
    #[arg(long, default_value = "claude")]
    claude_bin: String,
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
            AccountsCommand::Disable(args) => {
                let credentials = credentials_config_for(config)?;
                crate::credentials::standing_cmd::run_disable(config, &credentials, args, false)
                    .await
            }
            AccountsCommand::Enable(args) => {
                let credentials = credentials_config_for(config)?;
                crate::credentials::standing_cmd::run_enable(config, &credentials, args, false)
                    .await
            }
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
    // The setup-token method has its own plan: a pasted token (`--key-stdin`,
    // `--key-file`) is stored, anything else is minted here.
    let wanted_method = caps.onboarding_method(args.method.as_deref());
    if wanted_method.is_some_and(|method| method.kind == OnboardingMethodKind::SetupToken) {
        if args.key_stdin || args.key_file.is_some() {
            if let Some(method) = wanted_method {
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
        }
        let plan = ah_rest_server::handlers::login::submission_plan(
            &caps,
            args.method.as_deref(),
            args.label.as_deref(),
            fields,
            !args.no_probe,
            args.replace,
        )?;
        return add_setup_token(config, plan, &args).await;
    }
    // The secret field of a key-shaped method: never from a flag, read only
    // once the method is known to want it.
    if let Some(method) = wanted_method.filter(|method| method.kind == OnboardingMethodKind::ApiKey)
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
    // The name is stored again: a removal of it recorded while the vault was
    // locked must not be sealed over the added account
    // (`specs/Credential-Minting-and-Sync.md` § Deleting an account across
    // devices, "A locked vault"). An onboarded key is an OpenCode account.
    if outcome.changed {
        crate::credentials::vault_bridge::drop_pending_removal(
            &credentials,
            &outcome.label,
            &ah_credentials::AgentSoftware::Opencode,
        )?;
    }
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

/// The `setup_token` method (`specs/Account-Onboarding.md` OB3): a pasted token
/// (`--key-stdin`, `--key-file`) is stored as the REST endpoint stores it, and
/// otherwise `claude setup-token` is run on this machine, through the same
/// mint `ah credentials mint --provider claude` uses. The CLI drives the
/// ceremony; the REST endpoint never does (`specs/Hard-Credential-Enrollment-and-
/// Transfer.md` section 1.5.2). Either way the result is a shared
/// `LongLivedIssuedToken`, and nothing is printed that could be the token.
async fn add_setup_token(
    config: &ConfigResult,
    plan: SubmissionPlan,
    args: &AddArgs,
) -> Result<()> {
    let SubmissionPlan::SetupToken {
        label,
        token,
        replace,
        ..
    } = plan
    else {
        bail!("internal error: the setup-token method planned a key");
    };
    if args.scope.is_some() {
        bail!(
            "--only/--scope are not supported with the setup-token method yet; add the account, \
             then restrict it with `ah policy`"
        );
    }
    let credentials = credentials_config_for(config)?;
    let outcome = match token {
        Some(token) => {
            ah_credentials::onboarding::onboard_setup_token(
                &credentials,
                &ah_credentials::onboarding::SetupTokenSubmission {
                    label,
                    token: token.expose().to_string(),
                    replace,
                },
            )
            .await?
        }
        None => mint_setup_token(&credentials, &label, replace, args).await?,
    };
    // The name is stored again: a removal of it recorded while the vault was
    // locked must not be sealed over the added account. A minted token's
    // store (`store_minted_account`) has dropped it already; a pasted one is
    // stored by `onboard_setup_token`, which knows nothing of the vault.
    if outcome.changed {
        crate::credentials::vault_bridge::drop_pending_removal(
            &credentials,
            &outcome.label,
            &ah_credentials::AgentSoftware::Claude,
        )?;
    }
    if args.json {
        writeln!(std::io::stdout(), "{}", serde_json::to_value(&outcome)?)?;
    } else if !outcome.changed {
        writeln!(
            std::io::stdout(),
            "Claude account '{}' ({}): already stored; nothing changed",
            outcome.label,
            outcome.account_id
        )?;
    } else if args.key_stdin || args.key_file.is_some() {
        writeln!(
            std::io::stdout(),
            "Claude account '{}' ({}): stored; it is checked on first use",
            outcome.label,
            outcome.account_id
        )?;
    }
    // A minted token's own summary was printed by the mint.
    Ok(())
}

/// Mint a setup token into `label` with `claude setup-token`. An occupied label
/// is refused before a token is spent unless `replace` is set; a failed or
/// cancelled mint stores nothing (the mint returns before any write).
async fn mint_setup_token(
    credentials: &ah_credentials::CredentialsConfig,
    label: &str,
    replace: bool,
    args: &AddArgs,
) -> Result<ah_credentials::onboarding::OnboardOutcome> {
    let registry = AccountRegistry::new(credentials.clone());
    registry.load().await?;
    let occupied = registry
        .find_account_by_name_and_agent(label, &ah_credentials::AgentSoftware::Claude)
        .await
        .is_some();
    if occupied && !replace {
        bail!(
            "account '{label}' already exists; pass --replace to mint a new setup token into it \
             (no token was minted)"
        );
    }
    crate::credentials::mint::run_mint(
        credentials,
        crate::credentials::mint::MintArgs::claude_setup_token(label, &args.claude_bin, args.json),
    )
    .await?;
    Ok(ah_credentials::onboarding::OnboardOutcome {
        label: label.to_string(),
        provider: "claude",
        account_id: format!("claude:{label}"),
        method: "setup_token",
        credential_kind: ah_credentials::CredentialKind::LongLivedIssuedToken.as_str(),
        probe: ah_credentials::onboarding::ProbeStatus::Unverified,
        changed: true,
    })
}

/// The secret field: `--key-file`, `--key-stdin`, or a no-echo prompt.
fn read_secret(args: &AddArgs, label: &str, help_url: Option<&str>) -> Result<String> {
    if let Some(path) = &args.key_file {
        // The read error is kept, the file content never quoted.
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("read the key file {}", path.display()))?;
        return Ok(text.trim().to_string());
    }
    let hint = help_url.map(|url| format!(" (from {url})")).unwrap_or_default();
    if args.key_stdin {
        if std::io::stdin().is_terminal() {
            // Typed or pasted on a terminal: the shared secret prompt, without
            // echo (CRED-AREQ11). A pipe is read to its end, as documented.
            let key = ah_secret_prompt::prompt_secret(&format!("{label}{hint}, not shown: "))
                .context("read the key from the terminal")?;
            return Ok(key.trim().to_string());
        }
        let mut text = zeroize::Zeroizing::new(String::new());
        std::io::stdin().read_to_string(&mut text).context("read the key from stdin")?;
        return Ok(text.trim().to_string());
    }
    crate::credentials::amp::read_secret_on_terminal(
        &format!("{label}{hint}, not shown: "),
        "pass the key with --key-stdin or --key-file, or run the command on a terminal to type it",
    )
}

/// One account as `list` and `show` print it: identifiers and state only.
///
/// `status` is the account's effective state: its standing's when that is
/// not `active` (`payment_expired`, `suspended`, …), so an account taken out
/// of use never reads as `active` (`MAS-AREQ8` measure c), else the
/// registry's status. `standing` is the record (spec § Shown) and
/// `standingLine` its one-line form.
fn account_view(account: &ah_credentials::types::Account, now_ms: i64) -> serde_json::Value {
    let standing = ah_credentials::standing::standing_of(account);
    let status = if standing.is_active() {
        format!("{:?}", account.status).to_ascii_lowercase()
    } else {
        standing.state.as_str().to_string()
    };
    serde_json::json!({
        "label": account.name,
        "agent": account.agent.cli_arg(),
        "accountId": format!("{}:{}", account.agent.cli_arg(), account.name),
        "aliases": account.aliases,
        "status": status,
        "credentialKind": account.credential_kind.map(|kind| kind.as_str()),
        "standing": ah_credentials::standing::standing_json(&standing),
        "standingLine": ah_credentials::standing::describe_standing(&standing, now_ms),
    })
}

async fn list(config: &ConfigResult, json: bool) -> Result<()> {
    let registry = AccountRegistry::new(credentials_config_for(config)?);
    registry.load().await?;
    let now_ms = chrono::Utc::now().timestamp_millis();
    let views: Vec<_> = registry
        .all_accounts()
        .await
        .iter()
        .map(|account| account_view(account, now_ms))
        .collect();
    if json {
        writeln!(std::io::stdout(), "{}", serde_json::to_string(&views)?)?;
    } else if views.is_empty() {
        writeln!(
            std::io::stdout(),
            "No accounts. Add one with `ah accounts add <provider>`."
        )?;
    } else {
        for line in list_lines(&views) {
            writeln!(std::io::stdout(), "{line}")?;
        }
    }
    Ok(())
}

/// The text lines of `ah accounts list`, one per [`account_view`]: the
/// account id, the status and the credential kind in columns, then the
/// standing line of an account whose standing is not `active`.
///
/// Each column is as wide as its widest cell (and at least as wide as the
/// fixed widths this table used to have, so a short list reads as before):
/// a status such as `credential_revoked` is wider than any registry status,
/// and a fixed width would push that row's later columns out of line. The
/// kind is padded only on a line that has a standing after it, so no line
/// ends in spaces.
fn list_lines(views: &[serde_json::Value]) -> Vec<String> {
    // In characters, as `format!`'s width pads.
    let width = |key: &str, minimum: usize| {
        views
            .iter()
            .map(|view| view[key].as_str().unwrap_or("-").chars().count())
            .max()
            .unwrap_or(0)
            .max(minimum)
    };
    let id_width = width("accountId", 32);
    let status_width = width("status", 10);
    let kind_width = width("credentialKind", 1);
    views
        .iter()
        .map(|view| {
            let id = view["accountId"].as_str().unwrap_or_default();
            let status = view["status"].as_str().unwrap_or_default();
            let kind = view["credentialKind"].as_str().unwrap_or("-");
            // A standing other than `active` says why, on the account's line.
            if view["standing"]["state"].as_str() == Some("active") {
                format!("{id:<id_width$} {status:<status_width$} {kind}")
            } else {
                format!(
                    "{id:<id_width$} {status:<status_width$} {kind:<kind_width$}  {}",
                    view["standingLine"].as_str().unwrap_or_default()
                )
            }
        })
        .collect()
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
    let view = account_view(&account, chrono::Utc::now().timestamp_millis());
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
