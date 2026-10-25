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

/// Apply the run-modes answers the wizard collected.
///
/// A mode the user was never shown (`None`) is left alone entirely. An answer
/// that cannot be applied is reported and skipped rather than aborting: the
/// rest of onboarding has already succeeded, and a machine that could not
/// switch on autostart is still a working install.
async fn apply_mode_answers(
    backend: &backend::CliOnboardingBackend<'_>,
    config: &crate::config::ConfigResult,
    answers: [Option<bool>; 2],
) {
    use ah_core::resident::ResidentMode;

    for (mode, answer) in [ResidentMode::Autostart, ResidentMode::AcceptRemoteTasks]
        .into_iter()
        .zip(answers)
    {
        let Some(enabled) = answer else { continue };
        if let Err(error) = backend.set_mode(mode, enabled).await {
            debug!(%error, mode = mode.as_str(), "could not apply the onboarding mode answer");
            println!(
                "Could not turn {} {}: {error:#}",
                mode.as_str(),
                if enabled { "on" } else { "off" }
            );
        }
    }

    // Record the autostart intent as well as the registration.
    //
    // The registration is that mode's source of truth, so `ah server autostart`
    // writes only that. But the daemon-start self-heal consults
    // `daemon.autostart` to decide whether a stale registration is one the user
    // asked for, and onboarding is where that intent is recorded
    // (Fleet-Connect M4 leaves this to M5 by design).
    //
    // It MUST be a boolean. `ah config set` renders every value as a string,
    // and `autostart = "true"` is not a boolean — the gate would read it as
    // "not asked for" and never heal the registration.
    if let Some(enabled) = answers[0] {
        if let Err(error) = record_autostart_intent(&config.paths.user, enabled) {
            debug!(%error, "could not record the autostart intent");
        }
    }
}

/// Write `daemon.autostart` as the boolean the self-heal gate reads.
///
/// Extracted so the production write is the one under test: a test that called
/// `write_config_key` itself proved only that the helper works, and a mutation
/// swapping this call to `toml::Value::String` survived it.
fn record_autostart_intent(target: &std::path::Path, enabled: bool) -> anyhow::Result<()> {
    crate::config_commands::write_config_key(
        target,
        ah_core::resident::ResidentMode::Autostart.config_key(),
        toml::Value::Boolean(enabled),
    )
}

/// Write `remote-server` only when the user config does not already set it.
///
/// Reads the user-scope file directly rather than the merged view: the merged
/// value can come from a system or repo layer, and "someone else configured a
/// server" is not the same question as "does this user's own file pin one".
/// Overwriting the user's own choice is the failure this guards against.
fn record_remote_server_if_unset(target: &std::path::Path, server: &str) -> anyhow::Result<()> {
    const KEY: &str = "remote-server";

    // The check is part of the patch, so it is re-made on the file as it is at
    // commit time: a value another writer put there in the meantime is kept
    // (Self-Hosted-Fleet M9, compare-and-swap commit).
    let edit = |document: &mut config_core::writer::toml_edit::Document| -> anyhow::Result<()> {
        let already_set = document.get(KEY).is_some()
            // The wizard writes its own keys under `[general]`, which the
            // loader hoists to the root, so a value there counts as set.
            || document
                .get("general")
                .and_then(|general| general.as_table_like())
                .is_some_and(|general| general.get(KEY).is_some());
        if !already_set {
            config_core::writer::set_dotted_item(
                document,
                KEY,
                &toml::Value::String(server.to_owned()),
            )?;
        }
        Ok(())
    };
    config_core::writer::edit_config_cas(target, &edit, &config_core::writer::CasOptions::default())
        .map(|_| ())
}

/// Whether an earlier run recorded that the user skipped signing in.
///
/// Read from the merged configuration, because a skip recorded in any scope is
/// still an answer the user gave.
fn sign_in_previously_skipped(config: &crate::config::ConfigResult) -> bool {
    config
        .resolved_json
        .get(SIGN_IN_SKIPPED_KEY)
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

/// Record that the user skipped signing in.
///
/// Written under `[general]`, the table the wizard already persists its
/// answers in and which the config loader hoists to the root. A boolean for the
/// same reason `daemon.autostart` is one: a quoted `"true"` is not a boolean
/// and would read back as "never asked".
fn record_sign_in_skip(target: &std::path::Path) -> anyhow::Result<()> {
    crate::config_commands::write_config_key(
        target,
        &format!("general.{SIGN_IN_SKIPPED_KEY}"),
        toml::Value::Boolean(true),
    )
}

/// The key recording a skipped sign-in. Hoisted out of `[general]` to the root
/// by the loader, which is why the read side looks for it unprefixed.
const SIGN_IN_SKIPPED_KEY: &str = "sign-in-skipped";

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
            wizard::WizardInputs {
                multiplexers,
                agents,
                browser_profiles: detection::detect_browser_profiles(),
                connection,
                modes,
                credentials_dir: crate::login::credentials_dir(config)?,
                sign_in_previously_skipped: sign_in_previously_skipped(config),
            },
            default_mux.as_deref(),
            &default_agents,
        )?;

        let outcome = match selections {
            Some(s) => s,
            None => {
                // User cancelled the wizard.
                println!("Onboarding cancelled.");
                return Ok(());
            }
        };

        // ---- Apply the run-mode answers ----
        //
        // Only answers the user was actually shown are applied: a step that did
        // not run leaves `None`, and switching a mode off because it was never
        // offered would be a decision the user did not make.
        apply_mode_answers(&backend, config, outcome.mode_answers).await;

        // Record a skip so the next run does not ask again. Only a fresh skip
        // is written: re-writing it on every run would churn the file, and
        // writing `false` when the step did not run would erase an earlier
        // decision the user has not revisited.
        if outcome.sign_in_skipped {
            if let Err(error) = record_sign_in_skip(&config.paths.user) {
                debug!(%error, "could not record that sign-in was skipped");
            }
        }

        // `remote-server` is recorded only when this run signed in AND the key
        // was previously unset (User-Onboarding.md §Step 4): a machine that
        // already points somewhere keeps pointing there, and onboarding never
        // silently repoints it.
        if let Some(server) = outcome.signed_in_to.as_deref() {
            if let Err(error) = record_remote_server_if_unset(&config.paths.user, server) {
                debug!(%error, "could not record the platform server");
            }
        }

        // ---- Persist selections ----
        let selections = outcome.selections;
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

    /// Self-Hosted-Fleet M9: the onboarding writers commit patches through the
    /// compare-and-swap writer. A comment and an unrelated key survive, and a
    /// `remote-server` an editor writes inside the race window wins over the
    /// wizard's default, because the "is it set?" check is re-made on the file
    /// as it is at commit time.
    #[test]
    #[serial_test::parallel(env)]
    fn test_onboard_writes_keep_comments_and_a_concurrent_remote_server() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "# mine\nui = \"tui\" # keep\n").expect("seed");

        config_core::writer::test_hooks::with_external_edit_before_publish(
            |target| {
                let text = std::fs::read_to_string(target).unwrap();
                std::fs::write(
                    target,
                    format!("remote-server = \"editor.example\"\n{text}"),
                )
                .unwrap();
            },
            || record_remote_server_if_unset(&path, "agent-harbor.com"),
        )
        .expect("write");
        record_sign_in_skip(&path).expect("record skip");
        record_autostart_intent(&path, true).expect("record autostart");

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("# mine") && text.contains("ui = \"tui\" # keep"),
            "{text}"
        );
        let after: toml::Value = text.parse().expect("valid TOML");
        assert_eq!(
            after.get("remote-server").and_then(|v| v.as_str()),
            Some("editor.example"),
            "the concurrent writer's server is kept and not overwritten:\n{text}"
        );
        assert_eq!(
            after["general"][SIGN_IN_SKIPPED_KEY].as_bool(),
            Some(true),
            "{text}"
        );
        assert_eq!(after["daemon"]["autostart"].as_bool(), Some(true), "{text}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_onboard_does_not_overwrite_existing_remote_server() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");

        // A config that already points somewhere keeps pointing there.
        std::fs::write(&path, "remote-server = \"my.server.example\"\n").expect("seed");
        record_remote_server_if_unset(&path, "agent-harbor.com").expect("write");
        let after: toml::Value =
            std::fs::read_to_string(&path).unwrap().parse().expect("valid TOML");
        assert_eq!(
            after.get("remote-server").and_then(|v| v.as_str()),
            Some("my.server.example"),
            "onboarding must never silently repoint a server the user already chose"
        );

        // The same when the value sits under `[general]`, which the loader
        // hoists to the root — it is set, whichever table it is written in.
        let general = dir.path().join("general.toml");
        std::fs::write(&general, "[general]\nremote-server = \"other.example\"\n").expect("seed");
        record_remote_server_if_unset(&general, "agent-harbor.com").expect("write");
        let after: toml::Value =
            std::fs::read_to_string(&general).unwrap().parse().expect("valid TOML");
        assert_eq!(
            after
                .get("general")
                .and_then(|g| g.get("remote-server"))
                .and_then(|v| v.as_str()),
            Some("other.example")
        );
        assert!(
            after.get("remote-server").is_none(),
            "and no duplicate is written at the root"
        );

        // An unset key IS recorded — the guard must not be a blanket refusal.
        let fresh = dir.path().join("fresh.toml");
        record_remote_server_if_unset(&fresh, "agent-harbor.com").expect("write");
        let after: toml::Value =
            std::fs::read_to_string(&fresh).unwrap().parse().expect("valid TOML");
        assert_eq!(
            after.get("remote-server").and_then(|v| v.as_str()),
            Some("agent-harbor.com")
        );
    }

    /// The autostart intent must land as a TOML **boolean**.
    ///
    /// Fleet-Connect M4 leaves this key to M5 and warns why in
    /// `fleet_connect_m4_e2e.rs`: `ah config set` renders every value as a
    /// string, and `autostart = "true"` is not a boolean, so the daemon-start
    /// self-heal gate reads it as "not asked for" and never repairs a stale
    /// registration. A string here would break the feature silently — nothing
    /// errors, the machine just quietly stops starting at login.
    #[test]
    #[serial_test::parallel(env)]
    fn the_autostart_intent_is_written_as_a_boolean_not_a_string() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");

        record_autostart_intent(&path, true).expect("write the autostart intent");

        let written = std::fs::read_to_string(&path).expect("read back");
        let parsed: toml::Value = written.parse().expect("valid TOML");
        let value = parsed
            .get("daemon")
            .and_then(|d| d.get("autostart"))
            .expect("daemon.autostart is present");
        assert_eq!(
            value.as_bool(),
            Some(true),
            "the gate reads a boolean; got {value:?} from:\n{written}"
        );
        assert!(
            !written.contains("\"true\""),
            "a quoted value is the failure this test exists for:\n{written}"
        );
    }
    use super::*;

    /// Ensure the header function doesn't panic (smoke test).
    #[test]
    #[serial_test::parallel(env)]
    fn test_print_header_does_not_panic() {
        // Captures stdout in tests; just verifying no crash.
        print_header();
    }
}
