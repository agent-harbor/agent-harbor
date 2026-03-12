// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! macOS-specific functionality for Agent Harbor CLI
//!
//! This module contains platform-specific code that only compiles on macOS,
//! including system extension management and FSKit extension activation.

pub mod system_extension;

use clap::Args;

#[derive(Args)]
pub struct MacOSArgs {
    #[command(subcommand)]
    pub subcommand: MacOSCommands,
}

#[derive(clap::Subcommand)]
pub enum MacOSCommands {
    /// Activate the FSKit filesystem extension
    ActivateFSKitExtension(system_extension::ActivateFSKitExtensionArgs),
}

pub async fn run(args: MacOSArgs) -> anyhow::Result<()> {
    match args.subcommand {
        MacOSCommands::ActivateFSKitExtension(args) => {
            system_extension::activate_fskit_extension(args).await
        }
    }
}
