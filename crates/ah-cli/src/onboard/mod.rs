// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(clippy::disallowed_methods)] // Onboard command prints human-readable output by design

//! `ah onboard` — Interactive first-time setup wizard.
//!
//! Launches a terminal-based wizard (built with ratatui) that guides the user
//! through mandatory configuration steps:
//!   1. Choose a terminal multiplexer (tmux, zellij, or screen).
//!   2. Select one or more coding agents (claude-code, codex, copilot, gemini, opencode).
//!
//! Selections are persisted to the user-scoped config file so subsequent `ah`
//! invocations use them automatically. Re-running `ah onboard` re-opens the
//! wizard with previous selections pre-selected.
//!
//! The wizard reuses the same detection routines that power `ah health` to
//! discover installed multiplexers and agents. All diagnostic output is routed
//! to log files to keep the interactive UI clean.

use ah_core::onboard::connection::OnboardingBackend;
use tracing::debug;

pub mod backend;
pub(crate) mod config_writer;
pub(crate) mod detection;
pub(crate) mod wizard;

use clap::Args;
use tracing::info;

/// CLI arguments for the `ah onboard` command.
///
/// The onboard command takes no arguments and no options. It launches an
/// interactive wizard for first-time setup (or reconfiguration).
#[derive(Args, Debug)]
#[command(
    about = "Launch the interactive onboarding wizard",
    long_about = "Launches an interactive onboarding wizard that configures `ah` for first-time \
                  use (or reconfiguration). It auto-detects supported tools on the system, walks \
                  through mandatory and optional steps, and persists the selected setup to the \
                  `ah` config file."
)]
pub struct OnboardArgs;

/// Every mode reported unavailable.
///
/// Used when the probe itself failed: the honest answer is "this run cannot
/// tell", and the step's own rule — ask only when at least one checkbox is
/// actionable — then skips it rather than offering switches that may not work.
fn unavailable_modes() -> ah_core::resident::ResidentModes {
    use ah_core::resident::{ModeStatus, ModeUnavailable, ResidentModes};
    let unknown = || ModeStatus::unavailable(ModeUnavailable::Unmanaged);
    ResidentModes {
        autostart: unknown(),
        accept_remote_tasks: unknown(),
        quick_launch_shortcuts: unknown(),
        always_on_voice: unknown(),
    }
}

impl OnboardArgs {
    /// Run the onboarding wizard.
    ///
    /// Orchestrates: header → detection → wizard → persistence.
    pub async fn run(self, config: &crate::config::ConfigResult) -> anyhow::Result<()> {
        // ---- Print header (before entering the TUI) ----
        print_header();

        // ---- Detection phase ----
        info!("Running tool detection for onboarding");

        let multiplexers = detection::detect_multiplexers();
        let agents = detection::detect_agents().await;

        // Check preconditions: at least one multiplexer must be installed.
        let has_available_mux = multiplexers.iter().any(|m| m.available);
        if !has_available_mux {
            anyhow::bail!(
                "No supported terminal multiplexer found.\n\n\
                 Agent Harbor requires one of: tmux, zellij, or GNU Screen.\n\
                 Please install at least one and re-run `ah onboard`.\n\n\
                 Install guides:\n\
                 • tmux:   https://github.com/tmux/tmux/wiki/Installing\n\
                 • zellij: https://zellij.dev/documentation/installation\n\
                 • screen: available via your system package manager (e.g. apt install screen)"
            );
        }

        // Check preconditions: at least one agent must be installed.
        let has_available_agent = agents.iter().any(|a| a.available);
        if !has_available_agent {
            anyhow::bail!(
                "No supported coding agent found.\n\n\
                 Agent Harbor requires at least one of:\n\
                 • Claude Code (claude-code)\n\
                 • Codex (codex)\n\
                 • GitHub Copilot (copilot)\n\
                 • Google Gemini CLI (gemini)\n\
                 • OpenCode (opencode)\n\n\
                 Please install at least one agent and re-run `ah onboard`."
            );
        }

        // Check preconditions: at least one agent must be authenticated.
        // Agents that are installed but not authenticated are shown in the
        // wizard but cannot be selected.
        let has_authenticated_agent = agents.iter().any(|a| a.available && a.authenticated);
        if !has_authenticated_agent {
            anyhow::bail!(
                "No authenticated coding agent found.\n\n\
                 The following agents are installed but not authenticated:\n\
                 {}\n\n\
                 Please authenticate at least one agent and re-run `ah onboard`.",
                agents
                    .iter()
                    .filter(|a| a.available && !a.authenticated)
                    .map(|a| format!("  • {}", a.display_name))
                    .collect::<Vec<_>>()
                    .join("\n")
            );
        }

        // ---- Read existing config for re-run defaults ----
        let (default_mux, default_agents) = config_writer::read_existing_selections();

        // ---- Resolve the two fleet questions before taking over the terminal ----
        //
        // Both probes touch the filesystem and may talk to a running daemon, so
        // they run here rather than inside the render loop. A probe that fails
        // is not fatal: the wizard degrades to not asking, which is the same
        // outcome as a machine where neither mode is available.
        let backend = backend::CliOnboardingBackend::new(config);
        let connection = match backend.detect_platform_connection().await {
            Ok(status) => status,
            Err(error) => {
                debug!(%error, "could not resolve the platform connection; treating as signed out");
                ah_core::onboard::connection::PlatformConnectionStatus::signed_out(
                    "agent-harbor.com",
                    "this computer",
                )
            }
        };
        let modes = match backend.detect_modes().await {
            Ok(modes) => modes,
            Err(error) => {
                debug!(%error, "could not resolve the resident modes; the run-modes step is skipped");
                unavailable_modes()
            }
        };

        // ---- Run interactive wizard ----
        let selections = wizard::run_wizard(
            multiplexers,
            agents,
            default_mux.as_deref(),
            &default_agents,
            connection,
            modes,
        )?;

        let selections = match selections {
            Some(s) => s,
            None => {
                // User cancelled the wizard.
                println!("Onboarding cancelled.");
                return Ok(());
            }
        };

        // ---- Persist selections ----
        config_writer::persist_selections(&selections).map_err(|e| {
            anyhow::anyhow!(
                "Failed to write configuration: {e}\n\n\
                 You can manually edit the config file at:\n   {}",
                config_writer::user_config_path().display()
            )
        })?;

        // ---- Post-wizard confirmation (printed outside TUI) ----
        println!();
        println!(
            "Configuration saved to {}",
            config_writer::user_config_path().display()
        );
        println!();
        println!("You are all set! ✅");
        println!("Next steps: Run `ah tui`");

        info!("Onboarding completed successfully");
        Ok(())
    }
}

/// Print the onboarding header with branding, version, and git commit.
///
/// The header is printed before the ratatui alternate screen takes over, so
/// it uses plain stdout. It includes:
/// - The Agent Harbor branding / ASCII logo
/// - The CLI version from Cargo metadata
/// - The git commit SHA (short) if embedded at build time
///
/// This function never triggers network access.
fn print_header() {
    // ASCII art logo — a simplified version of the TUI header logo.
    // Uses Unicode circle characters for a polished look.
    println!();
    println!("    ⬤");
    println!("  ⬤ ⬤ ⬤    agent");
    println!("⬤ ⬤   ⬤ ⬤  harbor");
    println!("  ⬤ ⬤ ⬤");
    println!("    ⬤");
    println!();

    // Version from Cargo.toml (injected by the build system via clap's version).
    let version = env!("CARGO_PKG_VERSION");
    print!("  v{version}");

    // Git commit SHA, if embedded at build time via the `GIT_SHA` env var.
    // This is set by CI or the Nix flake; when missing we simply omit it.
    if let Some(sha) = option_env!("GIT_SHA") {
        if !sha.is_empty() {
            print!(" ({sha})");
        }
    }
    println!();
    println!();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ensure the header function doesn't panic (smoke test).
    #[test]
    fn test_print_header_does_not_panic() {
        // Captures stdout in tests; just verifying no crash.
        print_header();
    }
}
