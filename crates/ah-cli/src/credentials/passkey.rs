// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials passkey …`: the Passkey Credential Importer's commands
//! (`specs/Passkey-Credential-Importer.md`; `specs/CLI/credentials.md`
//! § `ah credentials passkey`).
//!
//! Every subcommand here is a non-interactive machine path in the sense of the
//! spec's § Hard constraint: it prints account names, relying-party ids, counts
//! and configuration keys, and never key material.

use anyhow::Result;
use clap::{Args, Subcommand, ValueEnum};

use ah_credentials::CredentialsConfig;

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
pub async fn run_passkey(
    credentials_config: &CredentialsConfig,
    command: PasskeyCommands,
    json: bool,
) -> Result<()> {
    let _ = (credentials_config, command, json);
    anyhow::bail!("PCI-M1: `ah credentials passkey` is not implemented yet")
}
