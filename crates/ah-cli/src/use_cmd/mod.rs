// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah use` subcommand — automation substrates.

pub mod desktop;

use clap::{Args, Subcommand};

#[derive(Args, Clone, Debug)]
pub struct UseArgs {
    #[command(subcommand)]
    pub subcommand: UseCommands,
}

#[derive(Subcommand, Clone, Debug)]
pub enum UseCommands {
    /// Desktop automation commands
    Desktop(desktop::DesktopArgs),
}
