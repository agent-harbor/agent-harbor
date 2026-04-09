// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLI commands for executor management.
//!
//! This module implements the `ah executor` subcommand group, providing commands
//! to provision and manage remote executor machines. The primary subcommand is
//! `ah executor provision`, which installs Agent Harbor on a remote machine via
//! SSH or WinRM and optionally enrolls it as an executor.
//!
//! ## Example usage
//!
//! ```sh
//! # Provision a Linux machine via SSH
//! ah executor provision --host user@192.168.1.100
//!
//! # Provision with a custom SSH port and identity file
//! ah executor provision --host user@server.example.com --port 2222 --identity-file ~/.ssh/id_ed25519
//!
//! # Provision a Windows machine via WinRM
//! ah executor provision --host admin@windows-host --winrm
//!
//! # Provision and set up ZFS snapshot support
//! ah executor provision --host user@host --setup-zfs
//!
//! # Provision and immediately enroll as an executor
//! ah executor provision --host user@host --enroll --access-point https://ap.example.com
//! ```

pub mod provision;

use crate::agent;
use clap::{Args, Subcommand};

/// Executor management commands.
///
/// Provides subcommands for provisioning remote machines with Agent Harbor
/// and enrolling them as executors in an access point cluster.
#[derive(Debug, Clone, Args)]
pub struct ExecutorArgs {
    #[command(subcommand)]
    pub command: ExecutorCommands,
}

/// Available executor subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum ExecutorCommands {
    /// Provision a remote machine with Agent Harbor
    Provision(provision::ProvisionArgs),
    /// Enroll this machine as an executor with an Agent Harbor server
    ///
    /// Establishes a persistent QUIC connection to the server and
    /// maintains it to receive and execute RPC commands.
    Enroll(Box<agent::enroll::EnrollArgs>),
}

impl ExecutorArgs {
    /// Dispatch to the appropriate executor subcommand.
    ///
    /// This is the production entry point called from `main.rs`.
    pub async fn run(self) -> anyhow::Result<()> {
        match self.command {
            ExecutorCommands::Provision(args) => args.run().await,
            ExecutorCommands::Enroll(args) => args.run().await,
        }
    }
}
