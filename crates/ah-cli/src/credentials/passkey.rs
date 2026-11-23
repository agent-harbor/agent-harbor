// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials passkey …`: the Passkey Credential Importer's commands
//! (`specs/Passkey-Credential-Importer.md`; `specs/CLI/credentials.md`
//! § `ah credentials passkey`).
//!
//! Every subcommand here is a non-interactive machine path in the sense of the
//! spec's § Hard constraint: it prints account names, relying-party ids, counts
//! and configuration keys, and never key material.

#![allow(clippy::disallowed_methods)] // CLI prints to stdout/stderr.

use std::collections::BTreeSet;

use anyhow::Result;
use clap::{Args, Subcommand, ValueEnum};
use serde_json::json;

use ah_credentials::CredentialsConfig;
use ah_credentials::passkey::bitwarden::{BitwardenCli, BitwardenError, BwVaultStatus};
use ah_credentials::passkey::policy::{self, ProviderSupport};

use crate::credentials::standing_cmd::StandingExit;

/// `ah credentials passkey <command>`.
#[derive(Debug, Clone, Subcommand)]
pub enum PasskeyCommands {
    /// Import the passkeys of selected password-manager items into the vault
    /// as hard-factor credentials. Off by default: enabled only by
    /// `credentials.passkey-import.enabled = true` in your personal
    /// configuration.
    Import(Box<PasskeyImportArgs>),
    /// Show the effective passkey policy: whether import is enabled, which
    /// providers may sign in unattended, and which configuration values were
    /// ignored because an untrusted layer set them.
    Policy(PasskeyPolicyArgs),
}

/// Where the importer reads passkeys from (spec § Source).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PasskeySourceArg {
    /// The Bitwarden CLI (`bw`), one item at a time (decision 6).
    Bitwarden,
}

/// The options of `ah credentials passkey import`.
#[derive(Debug, Clone, Args)]
pub struct PasskeyImportArgs {
    /// The source adapter.
    #[arg(long, value_enum)]
    pub source: PasskeySourceArg,
    /// A source item to import (a Bitwarden item id); repeatable.
    #[arg(long = "item", value_name = "ID")]
    pub items: Vec<String>,
    /// Emit JSON (also accepted before the subcommand).
    #[arg(long)]
    pub json: bool,
}

/// The options of `ah credentials passkey policy`.
#[derive(Debug, Clone, Args)]
pub struct PasskeyPolicyArgs {
    /// Emit JSON (also accepted before the subcommand).
    #[arg(long)]
    pub json: bool,
}

/// Run one `ah credentials passkey` command.
///
/// Every run first prints, on stderr, each passkey key whose value the
/// trusted-layer floor ignored (spec § Policy, "Enabling"): the operator must
/// learn that a project tried to enable a feature only they may enable.
pub async fn run_passkey(
    credentials_config: &CredentialsConfig,
    command: PasskeyCommands,
    json: bool,
) -> Result<()> {
    for notice in &credentials_config.passkey.floor_notices {
        eprintln!("warning: {notice}");
    }
    match command {
        PasskeyCommands::Import(args) => run_import(credentials_config, &args, json || args.json),
        PasskeyCommands::Policy(args) => {
            print_policy(credentials_config, json || args.json);
            Ok(())
        }
    }
}

/// `ah credentials passkey import`.
///
/// The policy is checked before any source adapter starts, so a disabled
/// importer never runs `bw` (spec § Hard constraint, "Refusal by default").
/// PCI-M1 then reaches the Bitwarden adapter's first step, the vault status
/// probe; reading the selected items into the vault is PCI-M3 and PCI-M4, and
/// until they land an enabled run stops after the probe with
/// `passkey_import_unavailable`.
fn run_import(config: &CredentialsConfig, args: &PasskeyImportArgs, json: bool) -> Result<()> {
    if let Err(refusal) = config.passkey_policy().check_import() {
        return Err(fail(
            json,
            refusal.code(),
            refusal.to_string(),
            refusal.config_key(),
        ));
    }
    if args.items.is_empty() {
        return Err(fail(
            json,
            "passkey_no_items",
            "name at least one source item with `--item <ID>`".to_owned(),
            None,
        ));
    }
    match args.source {
        PasskeySourceArg::Bitwarden => {
            let status = BitwardenCli::from_path().and_then(|bw| bw.status());
            match status {
                Err(error) => Err(fail(json, error.code(), error.to_string(), None)),
                Ok(BwVaultStatus::Unauthenticated) => {
                    let error = BitwardenError::NotLoggedIn;
                    Err(fail(json, error.code(), error.to_string(), None))
                }
                Ok(BwVaultStatus::Locked | BwVaultStatus::Unlocked) => Err(fail(
                    json,
                    "passkey_import_unavailable",
                    "the Bitwarden CLI is ready, but reading passkeys from its items is not \
                     implemented yet (Passkey Credential Importer milestone PCI-M3); nothing \
                     was imported"
                        .to_owned(),
                    None,
                )),
            }
        }
    }
}

/// `ah credentials passkey policy`: the effective policy, after the
/// trusted-layer floor. Lists every confirmed provider and every provider any
/// trusted layer configured.
fn print_policy(config: &CredentialsConfig, json: bool) {
    let policy = config.passkey_policy();
    let mut providers: BTreeSet<&str> = policy::confirmed_providers().iter().copied().collect();
    providers.extend(policy.unattended.keys().map(String::as_str));
    let notices = &config.passkey.floor_notices;

    let rows: Vec<(&str, bool, ProviderSupport, bool)> = providers
        .into_iter()
        .map(|provider| {
            let enabled = policy.unattended_enabled(provider);
            let support = policy::provider_support(provider);
            // Effective without a recorded self-test: the self-test record is
            // PCI-M6, so a provider not known to support passkey sign-in stays
            // inert here.
            let effective = enabled && support == ProviderSupport::Confirmed;
            (provider, enabled, support, effective)
        })
        .collect();

    if json {
        let unattended: serde_json::Map<String, serde_json::Value> = rows
            .iter()
            .map(|(provider, enabled, support, effective)| {
                (
                    (*provider).to_owned(),
                    json!({
                        "key": policy::unattended_key(provider),
                        "enabled": enabled,
                        "support": support.as_str(),
                        "effective": effective,
                    }),
                )
            })
            .collect();
        println!(
            "{}",
            json!({
                "importEnabled": policy.import_enabled,
                "importKey": policy::PASSKEY_IMPORT_ENABLED_KEY,
                "unattended": unattended,
                "ignored": notices,
            })
        );
        return;
    }

    println!(
        "{} = {}",
        policy::PASSKEY_IMPORT_ENABLED_KEY,
        policy.import_enabled
    );
    for (provider, enabled, support, effective) in rows {
        println!(
            "{} = {enabled} (support: {}, effective: {effective})",
            policy::unattended_key(provider),
            support.as_str()
        );
    }
}

/// Print a refusal (on stderr; with `--json` also as the one object on
/// stdout, `{"error": {"code", "message", "configKey"?}}`) and return the
/// already-reported exit. The message names configuration keys and steps,
/// never key material.
fn fail(json: bool, code: &str, message: String, config_key: Option<String>) -> anyhow::Error {
    if json {
        let mut error = json!({ "code": code, "message": message });
        if let Some(key) = config_key {
            error["configKey"] = json!(key);
        }
        println!("{}", json!({ "error": error }));
    }
    eprintln!("Error: {message}");
    // `main` exits with this status without printing the error again.
    StandingExit { code: 1, message }.into()
}
