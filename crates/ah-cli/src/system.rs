// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(clippy::disallowed_methods)] // System command prints human-readable output by design

//! `ah system` — Platform-level system configuration commands.
//!
//! Groups operations that configure the host OS for Agent Harbor, such as
//! enabling the FSKit extension on macOS.

use anyhow::Result;
use clap::Subcommand;

#[derive(Subcommand, Clone)]
pub enum SystemCommands {
    /// Enable platform-specific system extensions (e.g. FSKit on macOS)
    EnableExtensions,
}

impl SystemCommands {
    pub async fn run(self) -> Result<()> {
        match self {
            SystemCommands::EnableExtensions => enable_extensions().await,
        }
    }
}

async fn enable_extensions() -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        if !agentfs::modes::is_macos_15_4_or_later() {
            println!("FSKit extensions require macOS 15.4 or later. Skipping.");
            return Ok(());
        }

        match agentfs::modes::enable_fskit_extension() {
            Ok(true) => {
                println!("FSKit extension enabled successfully.");
                // Give fskit_agent a moment to process the SIGHUP
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                if agentfs::modes::is_fskit_extension_active() {
                    println!("Extension is now active.");
                } else {
                    println!(
                        "Extension enabled but not yet active. It may take a moment to register."
                    );
                }
            }
            Ok(false) => {
                println!("FSKit extension was already enabled.");
                if agentfs::modes::is_fskit_extension_active() {
                    println!("Extension is active.");
                } else {
                    println!(
                        "Extension is enabled but not active. Try restarting the app or running:"
                    );
                    println!("  kill -HUP $(pgrep fskit_agent)");
                }
            }
            Err(e) => {
                anyhow::bail!("Failed to enable FSKit extension: {e}");
            }
        }
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    {
        println!("No platform extensions to enable on this OS.");
        Ok(())
    }
}
