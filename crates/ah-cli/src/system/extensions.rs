// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! System extension activation
//!
//! This module provides functionality to activate system-level extensions:
//! - macOS: FSKit filesystem extensions via SystemExtensions framework
//! - Other platforms: Currently no-op (reserved for future use)

use anyhow::Result;
use clap::Args;

#[derive(Args)]
pub struct ActivateExtensionsArgs {
    /// Bundle identifier of the extension to activate (macOS only)
    #[arg(long, default_value = "com.agentharbor.AgentHarbor.AgentHarborFS")]
    pub extension_id: String,
}

/// Activate system extensions (platform-specific implementation)
pub async fn activate_extensions(args: ActivateExtensionsArgs) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        activate_extensions_macos(args).await
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = args; // Suppress unused variable warning
        println!("ℹ️  System extension activation is only available on macOS");
        println!("   No action needed on this platform.");
        Ok(())
    }
}

#[cfg(target_os = "macos")]
async fn activate_extensions_macos(args: ActivateExtensionsArgs) -> Result<()> {
    use std::path::PathBuf;
    use std::process::Command;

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
