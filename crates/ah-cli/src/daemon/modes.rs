// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah server autostart` and `ah server remote-tasks` — the two user-facing
//! switches over software the installer already put on the machine.
//!
//! Neither command installs software. The service artifacts are laid down once
//! by the installer or the OS package, with the privileges that step already has
//! (`specs/Packaging.md` §_Installed Services vs. Activated Modes_), and that
//! includes the per-user startup service. These commands activate *modes*:
//! `autostart` writes the "run at startup" setting (`daemon.autostart`), which
//! the startup service reads at login, registering the service first where no
//! installer did; `remote-tasks` writes a config key and reconciles a data row.
//! Neither prompts for a password, in either direction, on any platform.
//!
//! The normative contract is `specs/Public/CLI.md`
//! §`ah server autostart / ah server remote-tasks`; the model is
//! `specs/Public/Auto-Daemonization.md` §_Resident modes_.

use std::path::PathBuf;

use ah_core::resident::{
    AutostartEngine, AutostartError, AutostartSpec, AutostartStatus, BACKGROUND_APP, DAEMON_APP,
    ModeStatus, ModeUnavailable, ResidentMode,
    autostart::LEGACY_TIER1_APP,
    daemon_identity_environment,
    start_at_startup::{LoginTargets, set_start_at_startup},
};
use anyhow::{Context, Result};
use clap::{Args, ValueEnum};
use serde::Serialize;

use crate::config::ConfigResult;
use crate::fleet;

/// The three verbs both mode commands share.
#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum)]
#[value(rename_all = "kebab-case")]
pub enum ModeVerb {
    /// Turn the mode on.
    Enable,
    /// Turn the mode off. A supported configuration, never an error state.
    Disable,
    /// Report what the platform supervisor and the daemon actually say.
    Status,
}

/// `ah server autostart <enable|disable|status> [--json]`.
#[derive(Args, Debug, Clone)]
pub struct AutostartArgs {
    #[arg(value_enum)]
    pub action: ModeVerb,

    /// Emit machine-readable JSON.
    #[arg(long)]
    pub json: bool,
}

/// `ah server remote-tasks <enable|disable|status> [--json]`.
#[derive(Args, Debug, Clone)]
pub struct RemoteTasksArgs {
    #[arg(value_enum)]
    pub action: ModeVerb,

    /// Emit machine-readable JSON.
    #[arg(long)]
    pub json: bool,
}

// =============================================================================
// Rendered answers
// =============================================================================

/// What `ah server autostart` prints.
#[derive(Debug, Clone, Serialize)]
pub struct AutostartReport {
    pub mode: &'static str,
    /// The "run at startup" setting (`daemon.autostart`) as the configuration
    /// resolves it after this invocation: whether the startup service starts a
    /// daemon at login. Distinct from `state`, which is the registration.
    pub run_at_startup: bool,
    /// Where the setting was written, when this invocation wrote it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_file: Option<PathBuf>,
    /// `None` for `status`; what happened to the registration otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<&'static str>,
    #[serde(flatten)]
    pub status: AutostartStatus,
    /// The same state in the shared shape the onboarding front-ends consume.
    pub mode_status: ModeStatus,
    /// The Background Process's login registration, which the same toggle
    /// writes and removes (Q5, operator, 2026-11-18). Absent for `status`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background_process: Option<BackgroundProcessReport>,
}

/// The Background Process half of `ah server autostart`.
#[derive(Debug, Clone, Serialize)]
pub struct BackgroundProcessReport {
    /// What happened to the registration; absent when nothing was done.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<&'static str>,
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registration: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// The Background Process binary this `ah` goes with: `AH_BACKGROUND_BIN`, or
/// `ah-background` beside the running `ah`. `None` on a host that has none (a
/// headless server), which then registers the daemon alone.
fn background_program() -> Option<PathBuf> {
    let named = std::env::var_os("AH_BACKGROUND_BIN")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from);
    let beside = || {
        std::env::current_exe().ok().and_then(|exe| {
            exe.parent()
                .map(|dir| dir.join(format!("ah-background{}", std::env::consts::EXE_SUFFIX)))
        })
    };
    named.or_else(beside).filter(|path| path.is_file())
}

/// What `ah server remote-tasks` prints.
#[derive(Debug, Clone, Serialize)]
pub struct RemoteTasksReport {
    pub mode: &'static str,
    /// `enabled` | `disabled` | `not-signed-in` | `policy-denied`.
    pub state: &'static str,
    /// The user's recorded intent (`daemon.accept-remote-tasks`), which is a
    /// different question from whether an enrollment is live.
    pub configured: bool,
    /// Where the intent was written, when this invocation wrote it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_file: Option<PathBuf>,
    /// The servers this machine holds an automatic enrollment with.
    pub enrollments: Vec<RemoteTasksEnrollment>,
    /// The daemon's reconciliation summary, when one was produced now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reconciled: Option<serde_json::Value>,
    pub notes: Vec<String>,
    pub mode_status: ModeStatus,
}

/// One automatic enrollment, as `remote-tasks status` reports it.
#[derive(Debug, Clone, Serialize)]
pub struct RemoteTasksEnrollment {
    pub name: String,
    pub server: String,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

const STATE_ENABLED: &str = "enabled";
const STATE_DISABLED: &str = "disabled";
const STATE_NOT_SIGNED_IN: &str = "not-signed-in";
const STATE_POLICY_DENIED: &str = "policy-denied";

// =============================================================================
// ah server autostart
// =============================================================================

impl AutostartArgs {
    pub async fn run(self, config: &ConfigResult, global_json: bool) -> Result<()> {
        let json = self.json || global_json;
        let report = run_autostart(self.action, config)?;
        emit(&report, json, || {
            let mut out = format!(
                "run at startup: {}\n{} = {}",
                if report.run_at_startup { "on" } else { "off" },
                ResidentMode::Autostart.config_key(),
                report.run_at_startup
            );
            if let Some(path) = &report.config_file {
                out.push_str(&format!(" ({})", path.display()));
            }
            out.push_str(&format!("\n{}", report.status.summary()));
            if let Some(action) = report.action {
                out = format!("{out}\n{action}");
            }
            for note in &report.status.notes {
                out.push_str(&format!("\n{note}"));
            }
            if let Some(background) = &report.background_process {
                out.push_str(&format!("\nbackground process: {}", background.state));
                if let Some(note) = &background.note {
                    out.push_str(&format!("\n{note}"));
                }
            }
            out
        })
    }
}

/// The registration `ah server autostart` writes.
///
/// The argv comes from the same builder `ensure_daemon_running` uses, so a
/// daemon started at login has the executable, log file, sockets and
/// environment of one any `ah` command spawns on demand: one payload identity.
/// A second identity would make the two churn each other on every
/// alternation. Only the command differs: the on-demand spawn runs the hidden
/// `ah daemon serve --daemon-child`, the service `ah server start
/// --no-access-point-loop` (Auto-Daemonization.md AD-AREQ7), because
/// `--at-startup` is a flag of `ah server start` alone.
pub fn daemon_autostart_spec() -> Result<AutostartSpec> {
    let options = crate::rest_cli::startup_service_local_daemon_ensure_options()
        .context("resolve the daemon spawn recipe for the login registration")?;
    let mut argv = options.spawn_args.into_iter();
    let program = argv
        .next()
        .context("the daemon spawn recipe names an executable")
        .map(PathBuf::from)?;
    let args: Vec<String> = argv
        .map(|arg| {
            arg.into_string()
                .map_err(|bad| anyhow::anyhow!("daemon spawn argument is not valid UTF-8: {bad:?}"))
        })
        .collect::<Result<Vec<_>>>()?;
    // `--at-startup` makes the service read the run-at-startup setting before
    // anything else and exit 0 when it is off (CLI/server.md § `ah server
    // start`). The rest of the argv is the startup service's recipe, which
    // starts the daemon every `ah` command expects.
    let args = args.into_iter().chain([AT_STARTUP_FLAG.to_owned()]);
    // Started at login beside a daemon that is already running, the unit's
    // daemon exits with DAEMON_ALREADY_RUNNING_EXIT_STATUS: that daemon is
    // serving, so the unit must not restart in a loop beside it.
    Ok(AutostartSpec::new(DAEMON_APP, program)
        .with_args(args)
        .with_environment(daemon_identity_environment())
        .with_success_exit_statuses([super::runtime::DAEMON_ALREADY_RUNNING_EXIT_STATUS])
        // Under `--at-startup` every deliberate end is exit 0 ("run at startup
        // is off", "a daemon is already serving"), so launchd may restart the
        // job after a crash, as the unit's `Restart=on-failure` does.
        .with_keep_alive_after_failure(true))
}

/// The `ah server start` flag the startup service passes
/// (`AccessPointArgs::at_startup`).
pub const AT_STARTUP_FLAG: &str = "--at-startup";

/// `ah server autostart <verb>`: the run-at-startup setting, over a startup
/// service that is always registered (Auto-Daemonization.md §_Toggling
/// afterwards_; product-owner decision of 2026-11-04).
///
/// * `enable` writes `daemon.autostart = true`, then registers the service (or
///   rewrites a stale registration AH owns) and starts it now **only when no
///   daemon is running**: beside a running daemon a start would just find the
///   instance lock held and exit.
/// * `disable` writes `daemon.autostart = false` and removes the login
///   registrations: the daemon's, and the Background Process's with it (one
///   "Start at startup" toggle, operator 2026-11-18). It stops nothing that is
///   running. A registration an installer owns is left to the installer; only
///   the setting changes for it. `enable` writes both registrations (the
///   Background Process's only where this host has one).
/// * `status` writes nothing.
///
/// The setting is written **before** the registration is touched, because a
/// service started by `enable` reads it at once; written after, the service
/// would see it off and exit. A platform that cannot register at all
/// (`unsupported`, `unmanaged`) is refused before anything is written, so the
/// setting never claims a mode the machine cannot have.
pub(crate) fn run_autostart(verb: ModeVerb, config: &ConfigResult) -> Result<AutostartReport> {
    let engine = AutostartEngine::for_current_host(DAEMON_APP)
        .context("resolve the per-user login registration paths")?;
    let spec = daemon_autostart_spec()?;
    let key = ResidentMode::Autostart.config_key();

    let mut start_deferred = false;
    let mut background_process = None;
    let (action, status, run_at_startup, config_file) = match verb {
        ModeVerb::Status => (
            None,
            engine.status(&spec),
            crate::daemon::runtime::run_at_startup_configured(&config.resolved_json),
            None,
        ),
        ModeVerb::Enable | ModeVerb::Disable => {
            let desired = verb == ModeVerb::Enable;
            // An enforced key is an administrator's decision about this host,
            // exactly as for `remote-tasks`: refuse rather than write a user
            // value the merge would discard and report success.
            crate::config_commands::refuse_pinned_write(
                &config.provenance,
                key,
                config_core::Scope::User,
                "change",
            )?;
            refuse_unregistrable(&engine.status(&spec))?;
            // A test that has not redirected the home is refused here, before
            // the setting is written, and not only by the registration below:
            // the setting would otherwise be saved for a change that cannot
            // happen.
            if let Some(guard) = engine.real_host_guard() {
                let operation = if desired { "register" } else { "remove" };
                guard
                    .check(operation, || engine.registration_id().unwrap_or_default())
                    .map_err(naming_error)?;
            }
            let target = config.paths.user.clone();
            write_mode_setting(&target, key, desired)?;
            start_deferred = desired && daemon_running();
            let start_now = desired && !start_deferred;
            // The setting is already written (the service reads it the moment
            // it starts), so a registration that fails now leaves it saved.
            // Say so rather than roll it back: the setting is what the user
            // asked for, and the next `enable`/`disable` or the installer's
            // own registration makes it effective.
            // One toggle, two registrations (Q5): the daemon's and the
            // Background Process's are written together and removed together.
            let background_engine = AutostartEngine::for_current_host(BACKGROUND_APP)
                .context("resolve the Background Process login registration paths")?;
            let legacy_engine = AutostartEngine::for_current_host(LEGACY_TIER1_APP)
                .context("resolve the legacy Background Process registration paths")?;
            let daemon_spec = spec.clone().with_start_now(start_now);
            let program = background_program();
            let both = set_start_at_startup(
                desired,
                &LoginTargets {
                    daemon: &engine,
                    daemon_spec: &daemon_spec,
                    background: &background_engine,
                    legacy: &legacy_engine,
                    background_program: program.as_deref(),
                },
            )
            .map_err(|err| {
                naming_error(err).context(format!(
                    "{key} = {desired} was saved in {}, but the login registrations could not \
                     all be changed, so the setting may not take full effect at login",
                    target.display()
                ))
            })?;
            let outcome = both.daemon;
            background_process = Some(BackgroundProcessReport {
                action: both.background.action.map(|action| action.as_str()),
                state: both.background.status.state.as_str(),
                registration: both.background.status.registration.clone(),
                note: both.background.note,
            });
            (
                Some(outcome.action.as_str()),
                outcome.status,
                desired,
                Some(target),
            )
        }
    };

    let mut status = status;
    if start_deferred {
        status.notes.push(
            "a daemon is already running, so the startup service was not started now; it \
             starts at the next login"
                .to_owned(),
        );
    }
    let legacy = legacy_ungated(&status);
    if legacy {
        status.notes.push(format!(
            "this registration was written by an earlier release and starts the daemon at \
             login whatever {key} says; `ah server autostart enable` or `disable` rewrites it"
        ));
    }

    // The mode is in effect only when the supervisor holds a registration that
    // will run AND the setting is on, or the registration predates the setting
    // and so starts the daemon regardless.
    let mut mode_status = ModeStatus::from(&status);
    mode_status.enabled = mode_status.enabled && (run_at_startup || legacy);

    Ok(AutostartReport {
        mode: ResidentMode::Autostart.as_str(),
        run_at_startup,
        config_file,
        action,
        mode_status,
        status,
        background_process,
    })
}

/// Record a mode's setting (`key = desired`) in the user configuration file
/// `target`, the one write both mode commands — and the onboarding wizard's
/// autostart answer (`onboard::record_autostart_intent`) — make.
///
/// A test process may not make it into the developer's own configuration
/// ([`refuse_real_user_config_write`]): the onboarding backend and these
/// commands load the configuration the environment names, so a test that
/// left `AH_HOME`, `HOME` and `XDG_CONFIG_HOME` alone switched the
/// developer's real `daemon.autostart` or `daemon.accept-remote-tasks`.
pub(crate) fn write_mode_setting(target: &std::path::Path, key: &str, desired: bool) -> Result<()> {
    write_mode_setting_with(
        target,
        key,
        desired,
        ah_domain_types::test_harness::under_test_process(),
        ah_core::user_home::resolve_os_account_home().as_deref(),
    )
}

/// [`write_mode_setting`] with the test-process verdict and the OS account's
/// home injected, so a test can prove the refusal over a temporary "real
/// home" instead of the developer's own.
pub(crate) fn write_mode_setting_with(
    target: &std::path::Path,
    key: &str,
    desired: bool,
    under_test: bool,
    os_home: Option<&std::path::Path>,
) -> Result<()> {
    refuse_real_user_config_write(target, under_test, os_home)?;
    crate::config_commands::write_config_key(target, key, toml::Value::Boolean(desired))
        .with_context(|| format!("record {key} = {desired} in {}", target.display()))
}

/// The directories the developer's own Agent Harbor configuration lives in
/// below the OS account's home `os_home`, on any platform
/// (`config_core::paths::platform_user_config_path` and
/// `xdg_user_config_path`, resolved with the real home).
fn real_user_config_dirs(os_home: &std::path::Path) -> [PathBuf; 3] {
    [
        os_home.join(".config").join("agent-harbor"),
        os_home.join("Library").join("Application Support").join("agent-harbor"),
        os_home.join("AppData").join("Roaming").join("agent-harbor"),
    ]
}

/// Refuse, in a test process, a write of the user configuration file
/// `target` when it lies in the developer's own configuration directory
/// below `os_home` ([`real_user_config_dirs`]). A pure decision, so a test can
/// exercise it with a home of its own.
///
/// The comparison is lexical and, where both exist, through canonical paths,
/// so a symlinked spelling of the real directory is caught too. A per-test
/// directory elsewhere below the real home (a test-run temporary root may
/// live there) is not the configuration and stays writable.
pub(crate) fn refuse_real_user_config_write(
    target: &std::path::Path,
    under_test: bool,
    os_home: Option<&std::path::Path>,
) -> Result<()> {
    let Some(os_home) = os_home.filter(|_| under_test) else {
        return Ok(());
    };
    let canonical_parent = target.parent().and_then(|parent| std::fs::canonicalize(parent).ok());
    let inside = |dir: &PathBuf| {
        target.starts_with(dir)
            || canonical_parent.as_ref().is_some_and(|parent| {
                std::fs::canonicalize(dir).is_ok_and(|dir| parent.starts_with(dir))
            })
    };
    if real_user_config_dirs(os_home).iter().any(inside) {
        anyhow::bail!(
            "refusing to write {} from a test process: it is the real user's configuration. \
             Point AH_HOME (or HOME and XDG_CONFIG_HOME) at a per-test directory, and set {} \
             there too so the login registration is redirected with it",
            target.display(),
            ah_core::user_home::AH_TEST_HOME_ENV
        );
    }
    Ok(())
}

/// Refuse a change the platform cannot honour, before anything is written.
fn refuse_unregistrable(status: &AutostartStatus) -> Result<()> {
    use ah_core::resident::AutostartState;
    match status.state {
        AutostartState::Unsupported => Err(naming_error(AutostartError::UnsupportedPlatform {
            os: std::env::consts::OS.to_owned(),
        })),
        AutostartState::Unmanaged => Err(naming_error(AutostartError::Unmanaged {
            detail: status.reason.clone().unwrap_or_default(),
        })),
        AutostartState::Enabled | AutostartState::Disabled => Ok(()),
    }
}

/// Whether the AH-owned registration on disk predates the run-at-startup
/// setting: it starts the daemon without `--at-startup`, so the setting does
/// not govern it until `enable` or `disable` rewrites it. Such a registration
/// reads stale, and the next `enable`, `disable` or self-heal rewrites it.
fn legacy_ungated(status: &AutostartStatus) -> bool {
    status.managed_by.is_none()
        && status.stale
        && status
            .registration
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .is_some_and(|artifact| !artifact.contains(AT_STARTUP_FLAG))
}

/// Whether a per-user daemon is serving now: its PID file names a live
/// process. Read-only; never takes the instance lock, which a daemon that is
/// starting at this moment needs.
fn daemon_running() -> bool {
    let pid_file = crate::daemon::resolve_active_pid_file_path();
    ah_server::pidfile::read_pid_file_opt(&pid_file)
        .ok()
        .flatten()
        .is_some_and(|existing| ah_server::pidfile::is_pid_alive(existing.pid))
}

/// Turn an [`AutostartError`] into the user's error without ever suggesting an
/// elevated alternative.
///
/// `UnsupportedPlatform` and `Unmanaged` already carry the whole explanation;
/// the point of this function is that there is exactly one conversion and it has
/// no "…try with sudo" branch to grow one.
fn naming_error(err: AutostartError) -> anyhow::Error {
    match err {
        AutostartError::Other(inner) => inner,
        named => anyhow::anyhow!("{named}"),
    }
}

// =============================================================================
// ah server remote-tasks
// =============================================================================

impl RemoteTasksArgs {
    pub async fn run(self, config: &ConfigResult, global_json: bool) -> Result<()> {
        let json = self.json || global_json;
        let report = run_remote_tasks(self.action, config).await?;
        emit(&report, json, || {
            let mut out = format!("accept remote tasks: {}", report.state);
            // The recorded intent is shown alongside the live state because the
            // two answer different questions: a signed-out machine reports
            // `not-signed-in` while still remembering that the user wants it to
            // accept work once they sign back in.
            out.push_str(&format!(
                "\n{} = {}",
                ResidentMode::AcceptRemoteTasks.config_key(),
                report.configured
            ));
            if let Some(path) = &report.config_file {
                out.push_str(&format!(" ({})", path.display()));
            }
            for enrollment in &report.enrollments {
                out.push_str(&format!(
                    "\n  {} -> {} [{}]",
                    enrollment.name, enrollment.server, enrollment.state
                ));
                if let Some(error) = &enrollment.last_error {
                    out.push_str(&format!("\n    last error: {error}"));
                }
            }
            for note in &report.notes {
                out.push_str(&format!("\n{note}"));
            }
            out
        })
    }
}

pub(crate) async fn run_remote_tasks(
    verb: ModeVerb,
    config: &ConfigResult,
) -> Result<RemoteTasksReport> {
    let key = ResidentMode::AcceptRemoteTasks.config_key();
    let mut notes = Vec::new();
    let mut config_file = None;
    let mut reconciled = None;

    let configured = match verb {
        ModeVerb::Status => fleet::accept_remote_tasks_from_config(config),
        ModeVerb::Enable | ModeVerb::Disable => {
            let desired = verb == ModeVerb::Enable;
            // An enforced key is an administrator's decision about this host;
            // silently writing a user-scope value that the merge would discard
            // would report success for a change that never took effect. The
            // pin may be on the key or on a table containing it (`daemon`).
            crate::config_commands::refuse_pinned_write(
                &config.provenance,
                key,
                config_core::Scope::User,
                "change",
            )?;
            let target = config.paths.user.clone();
            write_mode_setting(&target, key, desired)?;
            config_file = Some(target);

            // Poke the running daemon so the change takes effect now rather
            // than at the next daemon start. Enabling is a moment the user has
            // asked to be reachable, so a missing daemon is started; disabling
            // must never bring one up.
            let spawn = if desired {
                fleet::DaemonSpawn::IfAbsent
            } else {
                fleet::DaemonSpawn::Never
            };
            match fleet::poke_daemon_reconcile(spawn).await {
                Ok(Some(summary)) => {
                    reconciled = serde_json::from_str::<serde_json::Value>(&summary).ok();
                }
                Ok(None) => {
                    // No daemon is running. The registry still holds whatever
                    // the last pass left, so reconcile in process: turning the
                    // mode off must remove this machine's automatic rows even
                    // when nothing is up to be told about it.
                    let ctx = reconciliation_context(config, desired)?;
                    let (summary, _) = fleet::reconcile_once(&ctx)
                        .await
                        .context("reconcile the fleet for the new remote-tasks setting")?;
                    reconciled = serde_json::from_str::<serde_json::Value>(&summary.to_json()).ok();
                    notes.push(
                        "no daemon was running, so the change was applied in place; the next \
                         daemon start will honour it too"
                            .to_owned(),
                    );
                }
                Err(err) => notes.push(format!(
                    "the setting was saved, but the running daemon could not be asked to \
                     apply it now ({err:#}); the next daemon start will"
                )),
            }
            desired
        }
    };

    let ctx = reconciliation_context(config, configured)?;
    let signed_in = platform_session_exists(&ctx);
    let registry =
        ah_enroll_config::EnrollmentRegistry::load_or_default(&ctx.paths.registry_path())
            .unwrap_or_default();
    let enrollments: Vec<RemoteTasksEnrollment> = registry
        .enrollments
        .iter()
        .filter(|entry| entry.source == ah_enroll_config::EnrollmentSource::Auto)
        .map(|entry| RemoteTasksEnrollment {
            name: entry.name.clone(),
            server: entry.remote_server.clone(),
            state: format!("{:?}", entry.state).to_lowercase(),
            last_error: entry.last_error.clone(),
        })
        .collect();

    let policy_denied = enrollments.iter().find_map(|entry| {
        entry
            .last_error
            .as_ref()
            .filter(|error| error.contains(crate::server::enrollment_pool::POLICY_DENIED_MARKER))
    });

    let (state, mode_status) = if let Some(detail) = policy_denied {
        (
            STATE_POLICY_DENIED,
            ModeStatus::unavailable(ModeUnavailable::PolicyDenied {
                detail: (*detail).clone(),
            }),
        )
    } else if !signed_in {
        // Not signed in is an availability answer, not a failure: the control
        // stays visible and says why it cannot be used.
        (
            STATE_NOT_SIGNED_IN,
            ModeStatus::unavailable(ModeUnavailable::NotSignedIn),
        )
    } else if configured {
        (STATE_ENABLED, ModeStatus::enabled(true))
    } else {
        (STATE_DISABLED, ModeStatus::enabled(false))
    };

    if !configured {
        notes.push(
            "This computer contributes no capacity. You stay signed in, credentials keep \
             syncing, the fleet stays visible, and you can still reach sessions running on \
             your other machines."
                .to_owned(),
        );
    }

    Ok(RemoteTasksReport {
        mode: ResidentMode::AcceptRemoteTasks.as_str(),
        state,
        configured,
        config_file,
        enrollments,
        reconciled,
        notes,
        mode_status,
    })
}

/// A [`fleet::FleetContext`] whose `accept_remote_tasks` is the value this
/// invocation just decided, rather than the one the on-disk config had when the
/// process started.
pub(crate) fn reconciliation_context(
    config: &ConfigResult,
    accept_remote_tasks: bool,
) -> Result<fleet::FleetContext> {
    let mut ctx = fleet::FleetContext::for_host(config)
        .context("resolve this host's fleet-reconciliation inputs")?;
    ctx.accept_remote_tasks = accept_remote_tasks;
    Ok(ctx)
}

/// Whether a platform session exists at all.
///
/// "Signed in" is the availability precondition for this mode; the session's
/// freshness is the daemon's problem, and reporting `not-signed-in` for a merely
/// expired token would tell the user to do the wrong thing.
pub(crate) fn platform_session_exists(ctx: &fleet::FleetContext) -> bool {
    crate::login::session::SessionStore::load(&ctx.session_path)
        .map(|store| !store.is_empty())
        .unwrap_or(false)
}

// =============================================================================
// Output
// =============================================================================

fn emit<T: Serialize>(value: &T, json: bool, text: impl FnOnce() -> String) -> Result<()> {
    let rendered = if json {
        serde_json::to_string_pretty(value).context("render the mode report as JSON")?
    } else {
        text()
    };
    // Direct stdout write; these are user-facing CLI commands.
    #[allow(clippy::disallowed_methods)]
    {
        println!("{rendered}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use config_core::{InjectedLayer, Scope, load_all_with_injected, paths::Paths};

    /// A [`ConfigResult`] resolved only from `system_layer` (as the system
    /// scope) over files in `dir`, which do not exist.
    fn config_with_system_layer(
        dir: &std::path::Path,
        system_layer: serde_json::Value,
    ) -> ConfigResult {
        let paths = Paths {
            system: dir.join("system.toml"),
            user: dir.join("user.toml"),
            repo: None,
            repo_user: None,
            cli_config: None,
        };
        let resolved = load_all_with_injected(
            &paths,
            None,
            &[InjectedLayer::new(Scope::System, system_layer)],
        )
        .expect("resolve");
        let effective = resolved.sandbox_effective_config();
        ConfigResult {
            effective,
            config: serde_json::from_value(resolved.json.clone()).expect("typed config"),
            clamped_keys: crate::security_floor::ClampedConsumerKeys::resolve(
                &resolved.provenance,
                ah_config_types::policy_floor::SessionPolicy::UNRESTRICTED,
            ),
            provenance: resolved.provenance,
            resolved_json: resolved.json,
            paths,
            conflicts: resolved.conflicts,
            command_execution: Default::default(),
            layer_errors: resolved.layer_errors,
            sandbox_clamp: Default::default(),
            workspace: None,
            db_workspace: None,
            builtin_defaults: Vec::new(),
        }
    }

    /// In a test process, a mode setting is never written into the real
    /// user's configuration directory, on any platform's spelling of it; a
    /// per-test file — even one elsewhere below the real home — and any write
    /// outside a test are allowed.
    ///
    /// Regression: the onboarding REST test drove `autostart disable` through
    /// the real backend and wrote `daemon.autostart = false` into whichever
    /// user configuration its environment named. The decision is exercised
    /// over a temporary "real home", so a broken guard cannot touch the
    /// developer's own.
    #[test]
    #[serial_test::parallel(env)]
    fn a_test_process_never_writes_the_real_users_configuration() {
        let home = tempfile::tempdir().expect("tempdir");
        let os_home = home.path();
        let mut refused = Vec::new();
        for dir in real_user_config_dirs(os_home) {
            let target = dir.join("config.toml");
            refused.push((
                target.clone(),
                refuse_real_user_config_write(&target, true, Some(os_home))
                    .err()
                    .map(|e| e.to_string()),
                refuse_real_user_config_write(&target, false, Some(os_home)).is_ok(),
            ));
        }
        let allowed_in_test = [
            os_home.join(".aht-0123/run-1/ah-home/config.toml"),
            os_home.join("scratch/.config/agent-harbor/config.toml"),
        ]
        .map(|target| {
            let ok = refuse_real_user_config_write(&target, true, Some(os_home)).is_ok();
            (target, ok)
        });
        // Nothing was written by any of these decisions.
        let written = std::fs::read_dir(os_home).map(|entries| entries.count()).unwrap_or(0);
        crate::unit_test_log::logged(
            "a_test_process_never_writes_the_real_users_configuration",
            |log| {
                for (target, error, allowed_outside_test) in &refused {
                    log.ensure(
                        error.as_deref().is_some_and(|e| {
                            e.contains("real user's configuration")
                                && e.contains("AH_HOME")
                                && e.contains(ah_core::user_home::AH_TEST_HOME_ENV)
                        }),
                        format!("{} is refused in a test: {error:?}", target.display()),
                    )?;
                    log.ensure(
                        *allowed_outside_test,
                        format!("{} is writable outside a test", target.display()),
                    )?;
                }
                for (target, ok) in &allowed_in_test {
                    log.ensure(*ok, format!("{} is a per-test file", target.display()))?;
                }
                log.ensure(
                    written == 0,
                    format!("the decision wrote nothing ({written})"),
                )
            },
        );
    }

    /// `ah server remote-tasks enable|disable` refuses to write
    /// `daemon.accept-remote-tasks` when a system pin binds it — on the key, or
    /// on the `daemon` table containing it. Before the fix only the exact-key
    /// pin was refused; a table pin let the toggle write a user value the merge
    /// discarded and report success.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_remote_tasks_toggle_refuses_a_key_a_table_pin_or_a_leaf_pin_binds() {
        // The toggle is async and `logged` is not: run it first, then check
        // and log the outcomes.
        let temp = tempfile::tempdir().expect("tempdir");
        let mut outcomes = Vec::new();
        for (pin, verb) in [
            ("daemon", ModeVerb::Enable),
            ("daemon", ModeVerb::Disable),
            ("daemon.accept-remote-tasks", ModeVerb::Enable),
        ] {
            let config =
                config_with_system_layer(temp.path(), serde_json::json!({ "enforced": [pin] }));
            let error = run_remote_tasks(verb, &config).await.err().map(|e| e.to_string());
            outcomes.push((pin, verb, error));
        }
        let user_written = temp.path().join("user.toml").exists();
        crate::unit_test_log::logged(
            "the_remote_tasks_toggle_refuses_a_key_a_table_pin_or_a_leaf_pin_binds",
            |log| {
                for (pin, verb, error) in &outcomes {
                    let expected = format!(
                        "Cannot change 'daemon.accept-remote-tasks' in user scope: it is enforced \
                         by the system scope's pin on '{pin}', which a user value cannot override"
                    );
                    log.ensure(
                        error.as_deref() == Some(expected.as_str()),
                        format!("{verb:?} under a pin on {pin} is refused: {error:?}"),
                    )?;
                }
                log.ensure(!user_written, "no user config was written")
            },
        );
    }
}
