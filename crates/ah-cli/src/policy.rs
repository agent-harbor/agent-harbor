// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah policy`: account-centric repository policy
//! (`specs/Fleet-Account-Repo-Policy.md` §"CLI", milestone FP3).
//!
//! ```text
//! ah policy account <label> set   --scope <S> [--only <class,…>] [--org <slug,…>]
//!                                             [--tags <t,…>] [--allow-repo <id>]…
//!                                             [--deny-repo <id>]… [--json]
//! ah policy account <label> clear --scope <S> [--json]
//! ah policy show --scope <S> [--json]
//! ```
//!
//! `--scope` is required, with no default (operator directive). The `user`
//! scope writes this device's user configuration file and says that it is not
//! fleet-wide. The fleet-wide scopes (`org`, `team`, `workspace`, `repo`) are
//! database layers served from HMS; writing them needs HMS's admin
//! authorization and audit (milestone FP4), so they are refused here with that
//! reason rather than written somewhere they would not apply. The work is
//! `config_core::account_policy_store`; this module only parses and prints.

use std::io::Write as _;

use ah_config_types::account_policy::{AccountPolicyResolution, AccountRepoPolicy};
use anyhow::{Result, bail};
use clap::{Args, Subcommand};
use config_core::account_policy_store;

/// The scopes `--scope` names, in the spec's vocabulary.
const SCOPES: &[&str] = &["org", "team", "workspace", "repo", "user"];

/// `ah policy`.
#[derive(Args, Debug)]
pub struct PolicyArgs {
    #[command(subcommand)]
    command: PolicyCommand,
}

#[derive(Subcommand, Debug)]
enum PolicyCommand {
    /// Set or clear one account's repository policy.
    Account {
        /// The account label, or `<agent>:<label>`.
        label: String,
        #[command(subcommand)]
        action: AccountAction,
    },
    /// Show the account policies one layer holds (not the effective policy:
    /// that is `ah credentials resolve --explain`).
    Show {
        /// The layer: org, team, workspace, repo or user. Required.
        #[arg(long)]
        scope: String,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum AccountAction {
    /// Restrict the account: it is excluded from every repository the policy
    /// does not admit (deny-elsewhere, unclassified repositories included).
    Set {
        /// The layer: org, team, workspace, repo or user. Required.
        #[arg(long)]
        scope: String,
        /// Repository classifications the account may see
        /// (`open-source`, `personal`, `proprietary`).
        #[arg(long, value_delimiter = ',')]
        only: Vec<String>,
        /// Repository organizations the account may see.
        #[arg(long, value_delimiter = ',')]
        org: Vec<String>,
        /// Tags of which a repository must carry one.
        #[arg(long, value_delimiter = ',')]
        tags: Vec<String>,
        /// A repository id the account may see (repeatable).
        #[arg(long = "allow-repo")]
        allow_repos: Vec<String>,
        /// A repository id the account may never see (repeatable).
        #[arg(long = "deny-repo")]
        deny_repos: Vec<String>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Remove the account's policy from the layer.
    Clear {
        /// The layer: org, team, workspace, repo or user. Required.
        #[arg(long)]
        scope: String,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
}

/// The configuration file of a writable scope, or why the scope cannot be
/// written from this command.
pub(crate) fn layer_path(scope: &str) -> Result<std::path::PathBuf> {
    match scope {
        "user" => Ok(config_core::paths::discover_paths(None).user),
        "org" | "team" | "workspace" | "repo" => bail!(
            "--scope {scope} is a fleet-wide database layer served from HMS; writing it needs \
             HMS admin authorization and audit, which this version does not have yet \
             (Fleet-Account-Repo-Policy FP4). Use --scope user to restrict the account on this \
             device"
        ),
        other => bail!(
            "unknown --scope '{other}'; expected one of: {}",
            SCOPES.join(", ")
        ),
    }
}

/// `Some(list)` for a non-empty flag list, else `None` (unrestricted).
fn restriction(values: Vec<String>) -> Option<Vec<String>> {
    let values: Vec<String> = values
        .into_iter()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect();
    (!values.is_empty()).then_some(values)
}

/// The effective policy of `token` over this device's configuration layers
/// (the echo `set` and `clear` print; fleet layers join once FP4 serves them).
fn effective_policy(token: &str) -> Result<Option<AccountRepoPolicy>> {
    let resolved = config_core::load_all(&config_core::paths::discover_paths(None), None)?;
    let resolution = AccountPolicyResolution::from_layers(
        resolved
            .layers
            .iter()
            .map(|layer| (layer.scope.policy_tag(), layer.tier, &layer.json)),
    )
    .map_err(anyhow::Error::msg)?;
    Ok(resolution.effective.get(token).cloned())
}

fn print_outcome(
    json: bool,
    scope: &str,
    token: &str,
    layer: Option<&AccountRepoPolicy>,
    changed: bool,
) -> Result<()> {
    let effective = effective_policy(token)?;
    let mut out = std::io::stdout();
    if json {
        writeln!(
            out,
            "{}",
            serde_json::json!({
                "scope": scope,
                "account": token,
                "layer": layer,
                "effective": effective,
                "changed": changed,
                "fleetWide": scope != "user",
            })
        )?;
        return Ok(());
    }
    let state = if changed { "updated" } else { "unchanged" };
    writeln!(
        out,
        "{token}: {state} in the {scope} layer (this device only, not fleet-wide)"
    )?;
    match effective {
        Some(policy) => writeln!(out, "effective: {}", serde_json::to_string(&policy)?)?,
        None => writeln!(out, "effective: unrestricted")?,
    }
    Ok(())
}

impl PolicyArgs {
    /// Run the command.
    pub async fn run(self) -> Result<()> {
        match self.command {
            PolicyCommand::Account { label, action } => match action {
                AccountAction::Set {
                    scope,
                    only,
                    org,
                    tags,
                    allow_repos,
                    deny_repos,
                    json,
                } => {
                    let path = layer_path(&scope)?;
                    let policy = AccountRepoPolicy {
                        allowed_classifications: restriction(only),
                        allowed_organizations: restriction(org),
                        allowed_tags: restriction(tags),
                        allowed_repos: restriction(allow_repos),
                        denied_repos: restriction(deny_repos),
                    };
                    let changed = account_policy_store::set_policy(&path, &label, &policy)?;
                    print_outcome(json, &scope, &label, Some(&policy), changed)
                }
                AccountAction::Clear { scope, json } => {
                    let path = layer_path(&scope)?;
                    let changed = account_policy_store::clear_policy(&path, &label)?;
                    print_outcome(json, &scope, &label, None, changed)
                }
            },
            PolicyCommand::Show { scope, json } => {
                let path = layer_path(&scope)?;
                let layer = account_policy_store::read_layer(&path)?;
                let mut out = std::io::stdout();
                if json {
                    writeln!(
                        out,
                        "{}",
                        serde_json::json!({ "scope": scope, "accounts": layer })
                    )?;
                } else if layer.is_empty() {
                    writeln!(out, "The {scope} layer holds no account policy.")?;
                } else {
                    for (token, policy) in &layer {
                        writeln!(out, "{token}: {}", serde_json::to_string(policy)?)?;
                    }
                }
                Ok(())
            }
        }
    }
}
