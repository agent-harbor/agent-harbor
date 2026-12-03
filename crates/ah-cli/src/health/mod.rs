// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(clippy::disallowed_methods)] // Health command prints human-readable output by design

//! Health check commands

pub(crate) mod agents;
mod automation_host_check;
mod browser_profiles;
mod caches;
pub(crate) use agent_browser_profiles_utils::cookie_check;
pub(crate) mod checks;
mod credentials;
mod daemon_check;
mod daemon_fix;
mod daemon_resources;
pub(crate) mod desktop_check;
mod environment;
mod formatters;
mod fs_snapshot;
pub(crate) mod grant_fix;
pub(crate) mod grants;
mod inbox_check;
mod key_custody;
#[cfg(unix)]
mod leaks;
mod local_state;
mod proxy_check;
pub mod proxy_trust;
mod screen_capture;
#[cfg(debug_assertions)]
pub(crate) mod scripted_grants;
mod self_test;
mod session_trust_check;
mod snapshot_daemon_check;
pub mod starting_points;
pub(crate) mod terminal;
mod types;

pub use self_test::{SelfTestReport, run_self_test};

use crate::SubcommandOverrides;
use crate::tui::FsSnapshotsType;
use ah_core::desktop_input::Grant;
use ah_local_db::Database;
use anyhow::Context;
use clap::Args;
use formatters::{JsonFormatter, StyledFormatter};
use std::path::PathBuf;
use tracing::{info, warn};

/// `--checks` value validator: an id list or `all` (clap reports the error with
/// exit status 2).
fn parse_checks_arg(value: &str) -> Result<String, String> {
    checks::parse_selection(value).map(|_| value.to_string())
}

/// Agent credential checking level
#[derive(Clone, Debug, clap::ValueEnum)]
pub enum AgentCredentialCheck {
    /// Skip credential checking entirely
    Skip,
    /// Check credentials with standard behavior (default)
    Check,
    /// Check credentials and show sensitive token information (debug mode)
    Debug,
}

/// Arguments for the health command
#[derive(Args, Debug)]
#[command(about = "Perform diagnostic health checks")]
pub struct HealthArgs {
    /// Run quick installation self-test
    ///
    /// Verifies that all installed components work correctly:
    /// - Binary execution tests (ah, codex, codex-acp, claude-code-acp)
    /// - Node.js availability for claude-code-acp
    /// - FUSE availability
    /// - Sandbox smoke test
    ///
    /// This is ideal for verifying package installation.
    #[arg(long, help = "Run quick installation self-test")]
    pub(crate) self_test: bool,

    /// Supported agent types to check (default: all)
    #[arg(
        long,
        value_delimiter = ',',
        help = "Supported agent types (default: all; use 'none' to skip agent CLI probes)"
    )]
    pub(crate) supported_agents: Option<Vec<String>>,

    /// Output in JSON format
    #[arg(long, help = "Output in JSON format")]
    pub(crate) json: bool,

    /// Agent credential checking level
    #[arg(
        long,
        value_enum,
        default_value = "check",
        help = "Agent credential checking level: skip (don't check), check (standard, default), debug (shows secrets)"
    )]
    pub(crate) check_agent_credentials: AgentCredentialCheck,

    /// Path to analyze for filesystem snapshot provider status (default: current working directory)
    #[arg(long, help = "Path to analyze for filesystem snapshot provider status")]
    pub(crate) path: Option<PathBuf>,

    /// Skip filesystem snapshot provider detection
    #[arg(long, help = "Skip filesystem snapshot provider detection")]
    pub(crate) skip_fs: bool,

    /// Skip browser profile scanning
    #[arg(long, help = "Skip browser profile scanning")]
    pub(crate) skip_browser_profiles: bool,

    /// Run starting point health diagnostics
    ///
    /// Reports the state of the starting-point cache including active and
    /// tombstoned entries, stale or corrupted records, per-repository
    /// breakdown, and remediation suggestions.
    #[arg(
        long = "starting-points",
        help = "Run starting point health diagnostics"
    )]
    pub(crate) starting_points: bool,

    /// Run only the FUSE preflight probe and exit.
    ///
    /// Prints a single machine-readable line and exits 0 when FUSE is usable
    /// for the AgentHarborFS backend on this host, or 1 with the reason otherwise.
    /// This is the fast path consumed by `scripts/run-test-suite.sh` to gate
    /// FUSE-dependent tests; it skips the (slower) full health collection.
    #[arg(
        long = "fuse-preflight",
        help = "Probe FUSE/AgentHarborFS availability only, print a machine-readable result, and exit"
    )]
    pub(crate) fuse_preflight: bool,

    /// List configured devcontainer cache mounts + sizes and exit.
    ///
    /// Implements the `ah health` cache observability hook required by
    /// `specs/Nix-Devcontainer/Devcontainer-Cache-Guidelines.md`
    /// (§Observability). Discovers mounts from
    /// `~/.config/agent-harbor/cache-mounts.toml` (overrides) merged
    /// with the autodetect table of well-known package-manager caches.
    /// Use `--json` for machine-readable output.
    #[arg(
        long = "caches",
        help = "Report configured devcontainer cache mounts + sizes"
    )]
    pub(crate) caches: bool,

    /// Also check the CA of the `llm-api-proxy serve-remote --state-dir` DIR
    /// on this host (the **Proxy trust** section; RLP-AREQ4).
    #[arg(
        long = "proxy-state-dir",
        value_name = "DIR",
        help = "Also check the CA of the `llm-api-proxy serve-remote --state-dir` DIR on this host"
    )]
    pub(crate) proxy_state_dir: Option<PathBuf>,

    /// Skip the desktop automation check (the `desktop_automation` section).
    ///
    /// The check reads the desktop grants from the Agent Harbor daemon (macOS)
    /// or reports the platform's capabilities (Linux). It is on by default
    /// (`specs/CLI/repo.md` § "Check registry and issues", decision D3).
    #[arg(long = "skip-desktop", help = "Skip the desktop automation checks")]
    pub(crate) skip_desktop: bool,

    /// Run only the named registry checks and print their issues.
    ///
    /// Each id is one of `checks::CHECK_IDS` (`desktop`, `daemon`,
    /// `proxy-trust`, `inbox`, `automation-host`, `snapshot-daemon`); `all`
    /// runs every check.
    /// With `--json` the output is `{schemaVersion, checks, issues}` and nothing
    /// else, so a caller that needs only the issues receives no account data.
    #[arg(
        long = "checks",
        value_name = "ID,...|all",
        value_parser = parse_checks_arg,
        help = "Run only the named checks (desktop, daemon, proxy-trust, inbox, automation-host, snapshot-daemon, or all) and print their issues"
    )]
    pub(crate) checks: Option<String>,

    /// A health subcommand.
    #[command(subcommand)]
    pub(crate) command: Option<HealthCommand>,
}

/// `ah health` subcommands.
#[derive(clap::Subcommand, Debug)]
pub enum HealthCommand {
    /// Install or repair the trust of Agent Harbor's proxy CAs and the
    /// custody of their private keys, explaining each change and asking
    /// before making it (`specs/CLI/repo.md` § ah health fix-proxy-trust).
    FixProxyTrust(proxy_trust::FixProxyTrustArgs),
    /// macOS: ask the Agent Harbor daemon to raise the Accessibility prompt, so
    /// the grant is given to Agent Harbor (`specs/CLI/repo.md` § ah health
    /// fix-accessibility). Not applicable elsewhere.
    FixAccessibility(grant_fix::FixGrantArgs),
    /// macOS: ask the Agent Harbor daemon to raise the Screen Recording request
    /// (`specs/CLI/repo.md` § ah health fix-screen-recording). Not applicable
    /// elsewhere.
    FixScreenRecording(grant_fix::FixGrantArgs),
    /// Restart the Agent Harbor daemon from this build, replacing a daemon of
    /// another build (on macOS through launchd)
    /// (`specs/CLI/repo.md` § ah health fix-daemon, decision D4).
    FixDaemon(daemon_fix::FixDaemonArgs),
}

/// Run one `ah health` subcommand and exit with its status when it is not `0`.
async fn run_health_command(command: HealthCommand) -> anyhow::Result<()> {
    let code = match command {
        HealthCommand::FixProxyTrust(args) => proxy_trust::run_fix_proxy_trust(args).await?,
        HealthCommand::FixAccessibility(args) => {
            grant_fix::run_command(Grant::Accessibility, &args).await?
        }
        HealthCommand::FixScreenRecording(args) => {
            grant_fix::run_command(Grant::ScreenRecording, &args).await?
        }
        HealthCommand::FixDaemon(args) => daemon_fix::run_command(&args).await?,
    };
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}

impl HealthArgs {
    /// The registry context for this run: the grant service and the daemon's
    /// PID file, which the desktop and daemon checks read.
    fn health_context(&self) -> checks::HealthContext {
        let pid_file = crate::daemon::resolve_active_pid_file_path();
        let control_sock = crate::daemon::resolve_control_socket_path(None);
        let grants = grants::grant_service_for_process(&pid_file, &control_sock);
        checks::HealthContext::new(grants, pid_file, self.proxy_state_dir.clone())
    }

    /// Run the health check command.
    ///
    /// The `fs_snapshots` parameter is the global `--fs-snapshots` CLI flag. When set to a
    /// specific provider (e.g. `Git`), health detection uses that provider directly instead
    /// of running the auto-detection scoring algorithm. When `None` or `Auto`, auto-detection
    /// is used (the default).
    pub async fn run(self, fs_snapshots: Option<FsSnapshotsType>) -> anyhow::Result<()> {
        // `ah health fix-*` subcommands: proxy trust (RLP-AREQ4), the desktop
        // grants (GA8) and the daemon (GA8, D4).
        if let Some(command) = self.command {
            return run_health_command(command).await;
        }

        // `ah health --checks <ids>`: only the named registry checks, and their
        // issues. Read-only, and the exit status is unaffected by the issues.
        if let Some(selection) = &self.checks {
            let ids = checks::parse_selection(selection).map_err(anyhow::Error::msg)?;
            let ctx = self.health_context();
            let reports = checks::run_checks(&ids, &ctx).await;
            if self.json {
                #[allow(clippy::disallowed_methods)] // JSON output on stdout by design
                {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&checks::checks_json(&reports))?
                    );
                }
            } else {
                print!("{}", checks::format_checks_human(&reports));
            }
            return Ok(());
        }

        // Handle the fast FUSE-preflight-only path (used by the test runner to
        // gate FUSE-dependent tests). Short-circuit before the heavier full
        // health collection.
        if self.fuse_preflight {
            return Self::run_fuse_preflight(self.json);
        }

        // SC25 C4b: `ah health --caches` — short-circuit before the
        // full report.  Honours `--json` for scripting.
        if self.caches {
            let mode = if self.json {
                caches::OutputMode::Json
            } else {
                caches::OutputMode::Table
            };
            return caches::run(mode);
        }

        // Handle self-test mode
        if self.self_test {
            return self.run_self_test().await;
        }

        info!("Starting health check");

        // FUSE/AgentHarborFS preflight: surface a clear diagnostic + remediation when
        // the host can't mount AgentHarborFS in its default (`allow_other`)
        // configuration. This is the same probe the test runner uses to gate
        // FUSE-dependent tests, so `ah health` and the suite agree.
        let fuse_preflight = agentharborfs_proto::fuse_preflight::probe();

        // Detect display/GPU capabilities (display server, GPU render node,
        // software-vs-hardware render mode, nested compositor) — these drive
        // how browser/desktop automation launches on this host.
        let environment_caps = environment::collect();

        // Collect terminal environment info with versions
        let environments = terminal::get_terminal_environments_with_versions();

        // Detect the current shell
        let shell = terminal::detect_current_shell();

        let multiplexers = terminal::get_multiplexer_status();

        // Collect agent health status
        let agent_statuses = agents::collect_agent_health(self.supported_agents.as_deref()).await;

        // Collect credential account health status
        let credential_health = credentials::collect_credential_health().await;

        // Collect browser profiles health unless skipped
        let browser_profiles_health = if self.skip_browser_profiles {
            None
        } else {
            Some(browser_profiles::collect_browser_profiles_health())
        };

        let browser_doctor_health = if self.skip_browser_profiles {
            None
        } else {
            Some(crate::browser::collect_doctor_health_for_profiles().await)
        };

        // Collect FS snapshot provider status unless skipped
        let fs_snapshot_status = if self.skip_fs {
            None
        } else {
            let path =
                self.path.clone().unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
            Some(fs_snapshot::collect_fs_snapshot_health(
                &path,
                fs_snapshots.as_ref(),
            ))
        };

        // Local state (DBISO-M7): the embedded head version and set digest of
        // every migration root. Constants of this binary; opens no store.
        let local_state = local_state::collect();

        // Key custody (SDS21): the active Tier-1/Tier-2 protection level and
        // the read budget it tightens to. Reads only presence markers; never
        // touches a key.
        let key_custody = key_custody::collect();

        // Screen capture (SDS27): which OS gate applies to silent screen
        // capture on this host (TCC, a Wayland portal, or none). Reads only the
        // session environment and installed portal service files; never the
        // display or the session bus.
        let screen_capture = screen_capture::collect();

        // Leaked resources: ZFS objects that outlived their owner and
        // sandboxes whose launcher is gone — the leak GC's own selection,
        // read-only (`specs/Task-Resource-Management.md` § "Owner death and
        // the leak GC").
        #[cfg(unix)]
        let leaks_report = leaks::collect().await;

        // Executor-Enrollment §3.1.1: whether the account agent sessions run
        // as here can become root, and so read an executor identity key on this
        // host. Informational, never fatal to the exit status.
        let session_root =
            tokio::task::spawn_blocking(crate::server::session_root_probe::probe_session_root)
                .await
                .unwrap_or_else(|error| {
                    ah_domain_types::executor_features::session_root::SessionRootReport::unknown(
                        None,
                        format!("the probe did not complete: {error}"),
                    )
                });

        // Proxy trust (RLP-AREQ4): reported, never fatal to the exit status.
        // The registry shares this one collection (`HealthContext::proxy_trust`).
        let ctx = self.health_context();
        let proxy_trust_checks = ctx.proxy_trust();
        if let Err(error) = proxy_trust_checks {
            warn!(error = %error, "the proxy trust checks could not run");
        }

        // The registry (HLTH-AREQ1): the desktop check (unless --skip-desktop,
        // D3), the daemon check and the proxy trust check. Their issues are
        // additive; the exit status is unchanged.
        let registry_reports =
            checks::run_checks(&checks::default_selection(self.skip_desktop), &ctx).await;
        let issues = checks::issues(&registry_reports);
        let desktop_section = registry_reports
            .iter()
            .find(|report| report.id == "desktop")
            .and_then(|report| report.section.clone());

        // Determine credential display and exit behavior based on check level
        let (show_credentials, exit_on_auth_failures) = match self.check_agent_credentials {
            AgentCredentialCheck::Skip => (false, false),
            AgentCredentialCheck::Check => (false, true),
            AgentCredentialCheck::Debug => (true, false),
        };

        // Check if any agent has authentication issues for exit code
        let has_auth_issues =
            agent_statuses.iter().any(|status| status.available && !status.authenticated);

        if has_auth_issues {
            warn!("Some agents are available but not authenticated");
        }

        if self.json {
            let formatter = JsonFormatter;
            let mut report = formatter.format_full_report(
                shell.as_ref(),
                &environments,
                &multiplexers,
                &agent_statuses,
                browser_profiles_health.as_ref(),
                fs_snapshot_status.as_ref(),
                show_credentials,
            );
            // Add credential health to JSON report
            if let serde_json::Value::Object(ref mut map) = report {
                map.insert(
                    "credentials".to_string(),
                    serde_json::to_value(&credential_health).unwrap_or_default(),
                );
                map.insert(
                    "fuse".to_string(),
                    serde_json::json!({
                        "usable": fuse_preflight.usable,
                        "reason": fuse_preflight.reason,
                        "remediation": fuse_preflight.remediation,
                    }),
                );
                map.insert(
                    "environment".to_string(),
                    serde_json::to_value(&environment_caps).unwrap_or_default(),
                );
                if let Some(doctor_health) = &browser_doctor_health {
                    map.insert(
                        "browser_doctor".to_string(),
                        serde_json::to_value(doctor_health).unwrap_or_default(),
                    );
                }
                map.insert(
                    "local_state".to_string(),
                    serde_json::to_value(&local_state).unwrap_or_default(),
                );
                map.insert(
                    "key_custody".to_string(),
                    serde_json::to_value(&key_custody).unwrap_or_default(),
                );
                map.insert(
                    "screen_capture".to_string(),
                    serde_json::to_value(&screen_capture).unwrap_or_default(),
                );
                map.insert(
                    "session_root".to_string(),
                    serde_json::to_value(&session_root).unwrap_or_default(),
                );
                #[cfg(unix)]
                map.insert(
                    "leaks".to_string(),
                    serde_json::to_value(&leaks_report).unwrap_or_default(),
                );
                map.insert(
                    "proxy_trust".to_string(),
                    match proxy_trust_checks {
                        Ok(checks) => serde_json::to_value(checks).unwrap_or_default(),
                        Err(error) => serde_json::json!({ "error": error }),
                    },
                );
                if let Some(section) = &desktop_section {
                    map.insert("desktop_automation".to_string(), section.clone());
                }
                map.insert(
                    "issues".to_string(),
                    serde_json::to_value(&issues).unwrap_or_default(),
                );
            }
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else {
            let tui_config = ah_tui::tui_config::TuiConfig::default();
            let theme = ah_tui::theme::Theme::from_tui_config(&tui_config).unwrap_or_default();
            let (width, _) = crossterm::terminal::size().unwrap_or((80, 24));

            let formatter = StyledFormatter::new(&theme, width);
            formatter.render_full_report(
                shell.as_ref(),
                &environments,
                &multiplexers,
                &agent_statuses,
                browser_profiles_health.as_ref(),
                fs_snapshot_status.as_ref(),
                show_credentials,
            )?;
            // Add credential health section to human output
            print!(
                "{}",
                credentials::format_credential_health_human(&credential_health)
            );

            // FUSE/AgentHarborFS preflight line.
            if fuse_preflight.usable {
                println!("\nFUSE (AgentHarborFS backend): OK");
            } else {
                println!("\nFUSE (AgentHarborFS backend): UNAVAILABLE");
                if let Some(reason) = &fuse_preflight.reason {
                    println!("  reason: {reason}");
                }
                if let Some(fix) = &fuse_preflight.remediation {
                    println!("  remediation: {fix}");
                }
            }
            print!("{}", environment::format_human(&environment_caps));
            print!("{}", local_state::format_human(&local_state));
            print!("{}", key_custody::format_human(&key_custody));
            print!("{}", screen_capture::format_human(&screen_capture));
            print!(
                "{}",
                crate::server::session_root_probe::format_human(&session_root)
            );
            #[cfg(unix)]
            print!("{}", leaks::format_human(&leaks_report));
            match proxy_trust_checks {
                Ok(checks) => print!("{}", proxy_trust::format_human(checks)),
                Err(error) => println!("\nProxy trust: could not be checked: {error}"),
            }
            if let Some(section) = &desktop_section {
                print!(
                    "{}",
                    crate::use_cmd::desktop::doctor::format_capability_section(section)
                );
            }
            print!("{}", checks::format_issues_human(&issues));
            if let Some(doctor_health) = &browser_doctor_health {
                print!(
                    "{}",
                    crate::browser::format_doctor_health_human(doctor_health)
                );
            }
        }

        // Append starting-points health diagnostics when requested.
        if self.starting_points {
            let db = Database::open_default()
                .await
                .context("Failed to open database for starting-points health check")?;
            self.run_starting_points_health_with_db(&db).await?;
        }

        // Exit with non-zero code if any requested agent tool is present but unauthenticated
        // unless configured not to exit on auth failures
        if has_auth_issues && exit_on_auth_failures {
            eprintln!(
                "Error: Some agent tools are available but not authenticated. Use --check-agent-credentials=skip to ignore this error."
            );
            info!("Exiting with code 1 due to authentication issues");
            std::process::exit(1);
        }

        info!("Health check completed successfully");
        Ok(())
    }

    /// Run only the FUSE/AgentHarborFS preflight probe, print a machine-readable
    /// result, and signal usability via the process exit code.
    ///
    /// `scripts/run-test-suite.sh` invokes `ah health --fuse-preflight` at
    /// suite startup and, when it reports unusable, exports
    /// `AH_TEST_FUSE_UNAVAILABLE=<reason>` so FUSE-dependent tests record a
    /// tracked skip (via `ci_skip_tracker`) instead of failing.
    fn run_fuse_preflight(json: bool) -> anyhow::Result<()> {
        let probe = agentharborfs_proto::fuse_preflight::probe();
        if json {
            println!(
                "{}",
                serde_json::to_string(&serde_json::json!({
                    "usable": probe.usable,
                    "reason": probe.reason,
                    "remediation": probe.remediation,
                }))?
            );
        } else if probe.usable {
            println!("FUSE_PREFLIGHT_OK");
        } else {
            // Single-line, easy for the shell runner to capture as a reason.
            println!(
                "FUSE_PREFLIGHT_UNAVAILABLE {}",
                probe.summary().unwrap_or_else(|| "FUSE unavailable".into())
            );
        }
        if !probe.usable {
            std::process::exit(1);
        }
        Ok(())
    }

    /// Run starting-points health diagnostics against the given database.
    ///
    /// This is the main entry point for testing: callers can pass an in-memory
    /// database populated with fixture data instead of requiring the real
    /// on-disk database.
    pub async fn run_starting_points_health_with_db(&self, db: &Database) -> anyhow::Result<()> {
        info!("Collecting starting-points health diagnostics");

        let report = starting_points::collect_starting_point_health(db).await?;

        if self.json {
            let json = starting_points::format_starting_point_health_json(&report);
            println!("{}", serde_json::to_string_pretty(&json)?);
        } else {
            print!(
                "{}",
                starting_points::format_starting_point_health_text(&report)
            );
        }

        Ok(())
    }

    /// Run the quick installation self-test
    async fn run_self_test(&self) -> anyhow::Result<()> {
        info!("Starting installation self-test");

        let report = self_test::run_self_test().await;

        if self.json {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else {
            print!("{}", self_test::format_human_readable(&report));
        }

        if !report.passed {
            info!("Self-test failed");
            std::process::exit(1);
        }

        info!("Self-test completed successfully");
        Ok(())
    }
}

impl SubcommandOverrides for HealthArgs {
    fn config_path(&self) -> &'static str {
        "health"
    }

    fn to_config_json(&self) -> serde_json::Value {
        let mut config = serde_json::Map::new();

        // Only include options that were explicitly provided and are config-relevant
        if let Some(ref supported_agents) = self.supported_agents {
            config.insert(
                "supported-agents".to_string(),
                serde_json::to_value(supported_agents).unwrap_or_default(),
            );
        }

        if config.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::Value::Object(config)
        }
    }
}
