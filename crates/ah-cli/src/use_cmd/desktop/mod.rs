// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah use desktop` subcommand — desktop automation substrate and diagnostics.

pub mod appium_manager;
pub mod doctor;
pub mod linux_substrate;
pub mod rustdesk_provider;
pub mod session_supervisor;
pub mod tree;

use clap::{Args, Subcommand};

#[derive(Args, Clone, Debug)]
pub struct DesktopArgs {
    #[command(subcommand)]
    pub subcommand: DesktopCommands,
}

#[derive(Subcommand, Clone, Debug)]
pub enum DesktopCommands {
    /// Check desktop automation prerequisites and report capabilities
    Doctor(doctor::DoctorArgs),
    /// Query the accessibility tree via Appium WebDriver
    Tree(tree::TreeArgs),
}
