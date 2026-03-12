// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! System Extension activation for macOS FSKit extensions
//!
//! This module provides functionality to request activation of FSKit filesystem
//! extensions using a helper binary that calls the macOS SystemExtensions framework.
//! FSKit extensions must be programmatically activated before they appear in
//! System Settings and can be used.

use anyhow::Result;
use clap::Args;
use std::path::PathBuf;
use std::process::Command;

#[derive(Args)]
pub struct ActivateFSKitExtensionArgs {
    /// Bundle identifier of the FSKit extension to activate
    #[arg(long, default_value = "com.agentharbor.AgentHarbor.AgentHarborFS")]
    pub extension_id: String,
}

/// Activate a FSKit extension by launching the host app which will trigger activation
pub async fn activate_fskit_extension(args: ActivateFSKitExtensionArgs) -> Result<()> {
    println!(
        "🔧 Requesting FSKit extension activation: {}",
        args.extension_id
    );
    println!();

    // Find the Agent Harbor app in /Applications
    let app_path = PathBuf::from("/Applications/Agent Harbor.app");

    if !app_path.exists() {
        anyhow::bail!(
            "Agent Harbor app not found at {}. Please install the app first.",
            app_path.display()
        );
    }

    println!("📱 Found Agent Harbor at: {}", app_path.display());
    println!("🚀 Launching app to trigger FSKit extension activation...");
    println!();

    // Launch the app using the `open` command
    let status = Command::new("open").arg(&app_path).status()?;

    if !status.success() {
        anyhow::bail!("Failed to launch Agent Harbor app");
    }

    println!("✅ App launched successfully!");
    println!();
    println!("📋 Next steps:");
    println!("   1. The app will request system extension activation");
    println!("   2. You may see a system dialog asking for approval");
    println!("   3. Grant approval when prompted");
    println!("   4. The extension should then appear in:");
    println!("      System Settings > General > Login Items & Extensions");
    println!();
    println!("💡 Note: FSKit extensions require user approval before they can be activated.");
    println!("   If the extension doesn't activate automatically, please check System Settings");
    println!("   and manually enable the 'AgentHarborFS' extension.");

    Ok(())
}
