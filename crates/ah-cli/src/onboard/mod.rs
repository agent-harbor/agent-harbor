// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(clippy::disallowed_methods)] // Onboard command prints human-readable output by design

//! `ah onboard` — Interactive first-time setup wizard.
//!
//! Launches a terminal-based wizard (built with ratatui) that guides the user
//! through the login-first sequence of `specs/User-Onboarding.md`:
//!   1. Connect to Agent Harbor and pull the account's vault (optional).
//!   2. Choose how Agent Harbor runs on this computer (optional).
//!   3. Choose a terminal multiplexer (tmux, zellij, or screen).
//!   4. Select one or more coding agents, importing or authenticating in place.
//!   5. Migrate browser sessions the vault does not already hold (optional).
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
}

/// The configuration writes one onboarding run makes once the wizard is done,
/// beyond the multiplexer and agent selections.
#[derive(Debug, Default, Clone, Copy)]
struct OnboardWrites<'a> {
    /// The autostart answer, when the run-modes step asked it.
    ///
    /// Recorded as `daemon.autostart`, the run-at-startup setting the startup
    /// service reads at login. `set_mode(Autostart, …)` (`ah server autostart
    /// enable|disable`) writes it too; onboarding records it here as well so
    /// that a pin on the key is reported in the wizard's own summary
    /// (`Not saved: …`) rather than only as a failed mode switch. It MUST be a
    /// boolean: `autostart = "true"` is not one, and the startup service would
    /// read it as off.
    autostart: Option<bool>,
    /// A fresh sign-in skip. Only a fresh skip is written: re-writing it on
    /// every run would churn the file, and writing `false` when the step did not
    /// run would erase an earlier decision the user has not revisited.
    sign_in_skipped: bool,
    /// The server this run signed in to. `remote-server` is recorded only when
    /// this run signed in AND the key was previously unset
    /// (User-Onboarding.md §Step 4): a machine that already points somewhere
    /// keeps pointing there.
    signed_in_to: Option<&'a str>,
}

/// What an onboarding run saved, and what it did not.
#[derive(Debug, Default)]
struct OnboardSaved {
    /// The files written, each once, in the order first written.
    files: Vec<std::path::PathBuf>,
    /// One refusal per value a pin kept out of the user scope; the
    /// admin-enforced value is in effect for each.
    enforced: Vec<config_core::provenance::PinnedWrite>,
    /// One message per write that failed.
    failed: Vec<String>,
}

impl OnboardSaved {
    fn wrote(&mut self, file: &std::path::Path) {
        if !self.files.iter().any(|known| known == file) {
            self.files.push(file.to_path_buf());
        }
    }
}

/// Make every configuration write of an onboarding run, each checked against
/// `pins` first (`specs/Configuration.md` §"Admin-enforced values").
///
/// The non-interactive core of `ah onboard`: the wizard collects the answers,
/// this persists them. A value a pin bound below the user scope covers is
/// **not written** — the merge would discard it — and is returned in
/// [`OnboardSaved::enforced`] instead; nothing is reported saved that was not.
/// Before, every write went straight to the file and the run printed
/// "Configuration saved … You are all set!" while a pinned value was silently
/// dropped by the merge.
///
/// `user_file` is the user-scope file the `daemon.autostart`,
/// `general.sign-in-skipped` and `remote-server` writes go to;
/// `selections_file` is the one the selections go to (ah-core's onboarding
/// path). An I/O failure writing the selections is returned as an error, as
/// before; one writing another key is reported in [`OnboardSaved::failed`].
fn persist_onboarding(
    pins: &config_core::provenance::Provenance,
    user_file: &std::path::Path,
    writes: OnboardWrites<'_>,
    selections_file: &std::path::Path,
    selections: &config_writer::OnboardSelections,
) -> anyhow::Result<OnboardSaved> {
    use ah_core::resident::ResidentMode;
    use config_core::Scope;

    let mut saved = OnboardSaved::default();
    let write = |saved: &mut OnboardSaved,
                 key: &str,
                 what: &str,
                 action: &dyn Fn() -> anyhow::Result<bool>| {
        if let Err(refusal) = pins.refuse_pinned_write("save", key, Scope::User) {
            saved.enforced.push(refusal);
            return;
        }
        match action() {
            Ok(true) => saved.wrote(user_file),
            Ok(false) => {}
            Err(error) => saved.failed.push(format!("could not record {what}: {error:#}")),
        }
    };

    if let Some(enabled) = writes.autostart {
        write(
            &mut saved,
            ResidentMode::Autostart.config_key(),
            "the autostart intent",
            &|| record_autostart_intent(user_file, enabled).map(|()| true),
        );
    }
    if writes.sign_in_skipped {
        write(
            &mut saved,
            SIGN_IN_SKIPPED_KEY,
            "that sign-in was skipped",
            &|| record_sign_in_skip(user_file).map(|()| true),
        );
    }
    if let Some(server) = writes.signed_in_to {
        // Only a write onboarding would make is checked: when the user's own
        // file already names a server, nothing is written and nothing refused.
        match remote_server_unset(user_file) {
            Ok(true) => write(
                &mut saved,
                REMOTE_SERVER_KEY,
                "the platform server",
                &|| record_remote_server_if_unset(user_file, server),
            ),
            Ok(false) => {}
            Err(error) => {
                saved.failed.push(format!("could not record the platform server: {error:#}"))
            }
        }
    }

    // The wizard reached this point, so the run is complete: the selections and
    // the `[onboarding].completed` record go in one write.
    let persisted =
        ah_core::onboard::persist_selections_at(selections_file, selections, pins, true).map_err(
            |e| {
                anyhow::anyhow!(
                    "Failed to write configuration: {e}\n\n\
                 You can manually edit the config file at:\n   {}",
                    selections_file.display()
                )
            },
        )?;
    if !persisted.written.is_empty() {
        saved.wrote(&persisted.path);
    }
    saved.enforced.extend(persisted.enforced);
    Ok(saved)
}

/// The summary `ah onboard` prints once the wizard is done: what was saved
/// where, each admin-enforced value that was not saved (key, pinning scope,
/// pinned path), each failed write — and "You are all set!" only when every
/// answer was saved.
fn render_onboard_summary(saved: &OnboardSaved) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(out);
    for file in &saved.files {
        let _ = writeln!(out, "Configuration saved to {}", file.display());
    }
    for refusal in &saved.enforced {
        let _ = writeln!(
            out,
            "Not saved: {refusal}. The admin-enforced value is in effect."
        );
    }
    for failure in &saved.failed {
        let _ = writeln!(out, "Not saved: {failure}");
    }
    let _ = writeln!(out);
    if saved.enforced.is_empty() && saved.failed.is_empty() {
        let _ = writeln!(out, "You are all set! ✅");
    } else {
        let _ = writeln!(
            out,
            "Onboarding is finished, but the settings listed as not saved above were not \
             changed."
        );
    }
    let _ = writeln!(out, "Next steps: Run `ah tui`");
    out
}

/// Write `daemon.autostart` as the boolean the self-heal gate reads.
///
/// Extracted so the production write is the one under test: a test that called
/// `write_config_key` itself proved only that the helper works, and a mutation
/// swapping this call to `toml::Value::String` survived it.
///
/// It goes through the same guarded write as `ah server autostart`
/// ([`crate::daemon::modes::write_mode_setting`]), so a test process can never
/// record the intent in the developer's own configuration.
fn record_autostart_intent(target: &std::path::Path, enabled: bool) -> anyhow::Result<()> {
    record_autostart_intent_with(
        target,
        enabled,
        ah_domain_types::test_harness::under_test_process(),
        ah_core::user_home::resolve_os_account_home().as_deref(),
    )
}

/// [`record_autostart_intent`] with the test-process verdict and the OS
/// account's home injected
/// ([`crate::daemon::modes::write_mode_setting_with`]).
fn record_autostart_intent_with(
    target: &std::path::Path,
    enabled: bool,
    under_test: bool,
    os_home: Option<&std::path::Path>,
) -> anyhow::Result<()> {
    crate::daemon::modes::write_mode_setting_with(
        target,
        ah_core::resident::ResidentMode::Autostart.config_key(),
        enabled,
        under_test,
        os_home,
    )
}

/// The key recording the platform server onboarding signed in to.
const REMOTE_SERVER_KEY: &str = "remote-server";

/// Whether the user's own file leaves `remote-server` unset.
///
/// Reads the user-scope file directly rather than the merged view: the merged
/// value can come from a system or repo layer, and "someone else configured a
/// server" is not the same question as "does this user's own file pin one".
/// The caller asks this to decide whether onboarding would write the key at
/// all — only a write it would make is checked against the pins.
fn remote_server_unset(target: &std::path::Path) -> anyhow::Result<bool> {
    if target.exists() {
        let existing = std::fs::read_to_string(target)?;
        let document = config_core::writer::parse_config_document(&existing, target)?;
        return Ok(!remote_server_set_in(&document));
    }
    Ok(true)
}

/// Whether `document` sets `remote-server`, at the root or under `[general]`
/// (the wizard writes its own keys under `[general]`, which the loader hoists
/// to the root, so a value there counts as set).
fn remote_server_set_in(document: &config_core::writer::toml_edit::Document) -> bool {
    document.get(REMOTE_SERVER_KEY).is_some()
        || document
            .get("general")
            .and_then(|general| general.as_table_like())
            .is_some_and(|general| general.get(REMOTE_SERVER_KEY).is_some())
}

/// Write `remote-server` only when the user config does not already set it,
/// answering whether it wrote. Overwriting the user's own choice is the
/// failure this guards against.
///
/// The check is part of the patch, so it is re-made on the file as it is at
/// commit time: a value another writer put there in the meantime is kept
/// (Self-Hosted-Fleet M9, compare-and-swap commit), and the answer is that of
/// the application that was committed.
fn record_remote_server_if_unset(target: &std::path::Path, server: &str) -> anyhow::Result<bool> {
    let wrote = std::cell::Cell::new(false);
    let edit = |document: &mut config_core::writer::toml_edit::Document| -> anyhow::Result<()> {
        let unset = !remote_server_set_in(document);
        wrote.set(unset);
        if unset {
            config_core::writer::set_dotted_item(
                document,
                REMOTE_SERVER_KEY,
                &toml::Value::String(server.to_owned()),
            )?;
        }
        Ok(())
    };
    config_core::writer::edit_config_cas(
        target,
        &edit,
        &config_core::writer::CasOptions::default(),
    )?;
    Ok(wrote.get())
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
    /// Orchestrates: header → vault pull (when signed in) → detection → wizard
    /// → persistence.
    pub async fn run(self, config: &crate::config::ConfigResult) -> anyhow::Result<()> {
        // ---- Print header (before entering the TUI) ----
        print_header();

        // ---- Detection phase ----
        info!("Running tool detection for onboarding");

        let multiplexers = detection::detect_multiplexers();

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

        // Detection reads the registry and vault this configuration names, the
        // ones the wizard's sign-in sync and imports write.
        let credentials = crate::credentials::commands::credentials_config_for(config)?;

        // ---- Resolve the two fleet questions before taking over the terminal ----
        //
        // Both probes touch the filesystem and may talk to a running daemon, so
        // they run here rather than inside the render loop. A probe that fails
        // is not fatal: the wizard degrades to not asking, which is the same
        // outcome as a machine where neither mode is available.
        let backend = backend::CliOnboardingBackend::new(config);
        let mut connection = match backend.detect_platform_connection().await {
            Ok(status) => status,
            Err(error) => {
                debug!(%error, "could not resolve the platform connection; treating as signed out");
                ah_core::onboard::connection::PlatformConnectionStatus::signed_out(
                    "agent-harbor.com",
                    "this computer",
                )
            }
        };

        // ---- Pull the vault first when this machine is already signed in ----
        //
        // A signed-in machine skips the connect step, so this is where its
        // sign-in sync happens (User-Onboarding.md § Re-Running Behavior):
        // credentials and browser sessions added on the user's other machines
        // are materialized before detection, and the steps that follow skip
        // them. Best-effort: a failed or slow pull is reported in the summary
        // and the wizard falls back to local detection.
        if connection.signed_in {
            println!("  Syncing your vault…");
            connection.vault_sync =
                backend::sync_account_vault_with_stored_session(&credentials, &connection.server)
                    .await;
            if let Some(error) = connection.vault_sync.as_ref().and_then(|s| s.error.as_deref()) {
                debug!(%error, "the pre-wizard vault pull did not complete");
            }
        }

        let agents = detection::detect_agents_in(&credentials).await;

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

        // No authentication precondition here. Zero authenticated agents is a
        // normal starting point: the wizard's sign-in and vault-sync step comes
        // first, and the agent step can import or authenticate in place.
        // Agents that are installed but not authenticated are shown in the
        // wizard but cannot be selected until they are.

        // ---- Read existing config for re-run defaults ----
        let (default_mux, default_agents) = config_writer::read_existing_selections();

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
                credentials: credentials.clone(),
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
        // offered would be a decision the user did not make. (A pinned
        // `daemon.accept-remote-tasks` is refused by the toggle itself, with the
        // pin named.)
        apply_mode_answers(&backend, outcome.mode_answers).await;

        // ---- Push what the browser step sealed ----
        //
        // The wizard seals migrated cookies into the vault but cannot push
        // from inside its synchronous event loop. A failed push loses nothing:
        // the sealed profile stays in the vault for the next push.
        if outcome.sealed_into_vault {
            let server = outcome.signed_in_to.clone().unwrap_or_else(|| backend.platform_server());
            if let Err(error) = backend::push_sealed_changes(&credentials, &server).await {
                debug!(%error, "could not push the sealed browser profile");
                println!(
                    "The migrated browser cookies are sealed into your vault but were not \
                     uploaded ({error:#}); `ah credentials push` uploads them."
                );
            }
        }

        // ---- Persist every answer, each behind the pin check ----
        //
        // Checked against the same resolution every `ah` command loads, so a
        // pin `ah config explain` shows is the pin that keeps a value out here.
        let saved = persist_onboarding(
            &config.provenance,
            &config.paths.user,
            OnboardWrites {
                autostart: outcome.mode_answers[0],
                sign_in_skipped: outcome.sign_in_skipped,
                signed_in_to: outcome.signed_in_to.as_deref(),
            },
            &config_writer::user_config_path(),
            &outcome.selections,
        )?;

        // ---- Post-wizard summary (printed outside TUI) ----
        print!("{}", render_onboard_summary(&saved));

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
        assert!(!record_remote_server_if_unset(&path, "agent-harbor.com").expect("write"));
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

    /// In a test process, the wizard's autostart answer is never recorded in
    /// the real user's configuration directory; outside a test it is, and a
    /// test's own file elsewhere is written as before.
    ///
    /// Regression: `ah server autostart` and `remote-tasks` refused that write
    /// from a test, but the wizard's own `daemon.autostart` write bypassed the
    /// guard. The decision runs over a temporary "real home", so a broken
    /// guard writes into it and never into the developer's own.
    #[test]
    #[serial_test::parallel(env)]
    fn a_test_process_never_records_the_autostart_intent_in_the_real_users_configuration() {
        let os_home = tempfile::tempdir().expect("tempdir");
        let real = os_home.path().join(".config").join("agent-harbor").join("config.toml");
        let per_test = os_home.path().join("per-test").join("config.toml");

        let refused = record_autostart_intent_with(&real, true, true, Some(os_home.path()));
        let refused_left_no_file = !real.exists();
        let outside_test = record_autostart_intent_with(&real, true, false, Some(os_home.path()));
        let written_outside_test = std::fs::read_to_string(&real).unwrap_or_default();
        let in_test_own_file =
            record_autostart_intent_with(&per_test, false, true, Some(os_home.path()));
        let written_per_test = std::fs::read_to_string(&per_test).unwrap_or_default();

        crate::unit_test_log::logged(
            "a_test_process_never_records_the_autostart_intent_in_the_real_users_configuration",
            |log| {
                log.ensure(
                    refused
                        .as_ref()
                        .is_err_and(|e| e.to_string().contains("real user's configuration")),
                    format!("the real configuration is refused in a test: {refused:?}"),
                )?;
                log.ensure(
                    refused_left_no_file,
                    format!("a refused write creates nothing at {}", real.display()),
                )?;
                log.ensure(
                    outside_test.is_ok() && written_outside_test.contains("autostart = true"),
                    format!(
                        "outside a test it is recorded: {outside_test:?}\n{written_outside_test}"
                    ),
                )?;
                log.ensure(
                    in_test_own_file.is_ok() && written_per_test.contains("autostart = false"),
                    format!(
                        "a test's own file is written: {in_test_own_file:?}\n{written_per_test}"
                    ),
                )
            },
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

    /// The pins of a system file holding `system`, over files in `dir`.
    fn system_pins(dir: &std::path::Path, system: &str) -> config_core::provenance::Provenance {
        let paths = config_core::paths::Paths {
            system: dir.join("system.toml"),
            user: dir.join("pins-user.toml"),
            repo: None,
            repo_user: None,
            cli_config: None,
        };
        std::fs::write(&paths.system, system).expect("write the system file");
        config_core::load_all(&paths, None).expect("resolve").provenance
    }

    fn read(path: &std::path::Path) -> String {
        std::fs::read_to_string(path).unwrap_or_else(|_| "(absent)".to_owned())
    }

    /// Every answer of one onboarding run, through the non-interactive core
    /// the wizard hands its answers to.
    fn all_answers() -> OnboardWrites<'static> {
        OnboardWrites {
            autostart: Some(true),
            sign_in_skipped: true,
            signed_in_to: Some("https://other.example"),
        }
    }

    fn selections() -> config_writer::OnboardSelections {
        config_writer::OnboardSelections {
            multiplexer: "zellij".to_owned(),
            agents: vec!["claude-code".to_owned()],
        }
    }

    /// THE DEFECT (`repro_onboard_pin`): with system pins on `multiplexer`,
    /// `remote-server` and the `daemon` table, onboarding wrote all three into
    /// the user file and printed "Configuration saved … You are all set!",
    /// while the merge discarded every one. Now each pinned value is not
    /// written and is reported with its pinning scope and pinned path, the
    /// unpinned ones (`agents`, `sign-in-skipped`) still are, and the summary
    /// does not claim the run is all set.
    #[test]
    #[serial_test::parallel(env)]
    fn onboarding_skips_and_reports_every_pinned_write() {
        crate::unit_test_log::logged("onboarding_skips_and_reports_every_pinned_write", |log| {
            let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
            let pins = system_pins(
                dir.path(),
                "enforced = [\"multiplexer\", \"remote-server\", \"daemon\"]\n\
                 multiplexer = \"tmux\"\nremote-server = \"https://corp.example\"\n",
            );
            let user = dir.path().join("user.toml");
            let selections_file = dir.path().join("selections.toml");

            let saved =
                persist_onboarding(&pins, &user, all_answers(), &selections_file, &selections())
                    .map_err(|e| format!("{e:#}"))?;
            let summary = render_onboard_summary(&saved);
            log.line(format!("user file:\n{}", read(&user)));
            log.line(format!("selections file:\n{}", read(&selections_file)));
            log.line(format!("summary:\n{summary}"));

            let mut refused: Vec<String> = saved.enforced.iter().map(ToString::to_string).collect();
            refused.sort();
            log.ensure(
                refused
                    == [
                        "Cannot save 'daemon.autostart' in user scope: it is enforced by the \
                         system scope's pin on 'daemon', which a user value cannot override",
                        "Cannot save 'multiplexer' in user scope: it is enforced by the system \
                         scope's pin on 'multiplexer', which a user value cannot override",
                        "Cannot save 'remote-server' in user scope: it is enforced by the system \
                         scope's pin on 'remote-server', which a user value cannot override",
                    ],
                format!("each pinned write is refused, naming the pin: {refused:?}"),
            )?;
            let user_text = read(&user);
            log.ensure(
                !user_text.contains("autostart") && !user_text.contains("other.example"),
                "the pinned daemon.autostart and remote-server are not written",
            )?;
            log.ensure(
                user_text.contains("sign-in-skipped = true"),
                "the unpinned sign-in skip is written",
            )?;
            let selections_text = read(&selections_file);
            log.ensure(
                !selections_text.contains("zellij"),
                "the pinned multiplexer is not written",
            )?;
            log.ensure(
                selections_text.contains("claude-code"),
                "the unpinned agents selection is written",
            )?;
            log.ensure(
                saved.failed.is_empty(),
                format!("no write failed: {:?}", saved.failed),
            )?;
            log.ensure(
                !summary.contains("You are all set"),
                "the summary does not claim success",
            )?;
            for refusal in &refused {
                log.ensure(
                    summary.contains(&format!(
                        "Not saved: {refusal}. The admin-enforced value is in effect."
                    )),
                    format!("the summary names {refusal}"),
                )?;
            }
            log.ensure(
                summary.contains(&format!("Configuration saved to {}", user.display()))
                    && summary.contains(&format!(
                        "Configuration saved to {}",
                        selections_file.display()
                    )),
                "the summary names the files that were written",
            )
        });
    }

    /// The positive control, one variable changed: no pin, and every answer
    /// is written and the run is all set.
    #[test]
    #[serial_test::parallel(env)]
    fn onboarding_writes_every_answer_when_nothing_is_pinned() {
        crate::unit_test_log::logged(
            "onboarding_writes_every_answer_when_nothing_is_pinned",
            |log| {
                let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
                let pins = system_pins(dir.path(), "");
                let user = dir.path().join("user.toml");
                let selections_file = dir.path().join("selections.toml");

                let saved = persist_onboarding(
                    &pins,
                    &user,
                    all_answers(),
                    &selections_file,
                    &selections(),
                )
                .map_err(|e| format!("{e:#}"))?;
                let summary = render_onboard_summary(&saved);
                log.line(format!("user file:\n{}", read(&user)));
                log.line(format!("summary:\n{summary}"));

                let user_text = read(&user);
                log.ensure(saved.enforced.is_empty(), "nothing is refused")?;
                log.ensure(
                    user_text.contains("autostart = true")
                        && user_text.contains("sign-in-skipped = true")
                        && user_text.contains("remote-server = \"https://other.example\""),
                    "every user-file answer is written",
                )?;
                log.ensure(
                    read(&selections_file).contains("multiplexer = \"zellij\""),
                    "the selections are written",
                )?;
                log.ensure(
                    summary.contains("You are all set! ✅"),
                    "the run is all set",
                )
            },
        );
    }

    /// A pin bound by the user scope itself does not refuse a user write (the
    /// user's own pin binds the scopes above it), and a value already in the
    /// user's file is not a write onboarding makes, so it is not refused.
    #[test]
    #[serial_test::parallel(env)]
    fn only_a_pin_below_the_user_scope_refuses_and_only_a_write_onboarding_makes() {
        crate::unit_test_log::logged(
            "only_a_pin_below_the_user_scope_refuses_and_only_a_write_onboarding_makes",
            |log| {
                let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
                let mut pins = system_pins(dir.path(), "enforced = [\"remote-server\"]\n");
                pins.pinned_by.insert("multiplexer".to_owned(), config_core::Scope::User);
                let user = dir.path().join("user.toml");
                std::fs::write(&user, "remote-server = \"https://mine.example\"\n")
                    .map_err(|e| e.to_string())?;
                let selections_file = dir.path().join("selections.toml");

                let saved = persist_onboarding(
                    &pins,
                    &user,
                    all_answers(),
                    &selections_file,
                    &selections(),
                )
                .map_err(|e| format!("{e:#}"))?;
                log.line(format!("enforced: {:?}", saved.enforced));
                log.ensure(
                    saved.enforced.is_empty(),
                    "neither the user's own pin nor an unmade write is refused",
                )?;
                log.ensure(
                    read(&selections_file).contains("multiplexer = \"zellij\""),
                    "a user-scope pin does not keep the user's own write out",
                )?;
                log.ensure(
                    read(&user).contains("remote-server = \"https://mine.example\""),
                    "the user's own server is kept",
                )
            },
        );
    }
}
