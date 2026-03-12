// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! System-level functionality for Agent Harbor CLI
//!
//! This module contains system-level operations such as extension activation.
//! Some functionality may be platform-specific and gated with cfg attributes.

pub mod extensions;

use clap::Args;

#[derive(Args)]
pub struct SystemArgs {
    #[command(subcommand)]
    pub subcommand: SystemCommands,
}

#[derive(clap::Subcommand)]
pub enum SystemCommands {
    /// Activate system extensions (FSKit on macOS)
    ActivateExtensions(extensions::ActivateExtensionsArgs),
}

pub async fn run(args: SystemArgs) -> anyhow::Result<()> {
    match args.subcommand {
        SystemCommands::ActivateExtensions(args) => extensions::activate_extensions(args).await,
    }
}
