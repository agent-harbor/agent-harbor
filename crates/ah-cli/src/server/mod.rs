// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah server` subcommand group.
//!
//! Wraps the existing access-point flat-args invocation (now reachable
//! via `ah server start` or, for backwards compatibility, by passing
//! the access-point flags directly to `ah server`) alongside the
//! M9 `ah server enrollment-agent` subcommand that runs the enrollment-
//! daemon on this host.

// BI2 — Phase-1 oneshot bootstrap (the `ExecStart` of
// `ah-bootstrap.service`). Not user-facing.
pub mod bootstrap_from_carrier;
// Decision A of the cloud launchers: runtime selection of the OSS Hub
// appliance's TLS mode and database (library; the hidden command is
// `ah server hub-select`).
#[cfg(unix)]
pub mod drop_privs_exec;
#[cfg(unix)]
pub mod hub_select;
#[cfg(unix)]
pub mod hub_selection;
#[cfg(unix)]
pub mod hub_status;
// M13 — the Windows counterpart of `drop-privs-exec`: obtain a primary
// token for the resolved user (no stored credential), load their
// profile, and `CreateProcessAsUserW` the agent.
pub mod enrollment_agent;
pub mod enrollment_ipc;
pub mod enrollment_pool;
pub mod key_custody;
#[cfg(windows)]
pub mod run_as_user;
// M13 — the policy half: which user an agent session runs as, resolved
// through the three decided sources in strict precedence.
pub mod session_identity;
// SC22 C2 — `ah server install --launch-at-login | --system`.
#[cfg(target_os = "macos")]
pub mod install;
#[cfg(unix)]
pub mod perm_setup;
// Durable-Execution-State-and-HA M5 — internal owner routing (any-replica
// ingress → proxy to shard owner over authenticated internal RPC, signed
// service principal + live membership re-check).
pub mod internal_routing;
// M15 — executor-resident pull-RPC dispatcher.
pub mod pull_rpc_dispatcher;
// Executor-Enrollment §6.7.1 — executor-side retention of terminal
// `ExecuteAgent` results, so a mid-run QUIC reconnect resumes the agent's work
// instead of discarding it.
pub mod agent_result_retention;
// The executor side of the hosted workspace verb: a hosted task's `.ah/` state,
// a hosted session's workspace inspection, snapshots, seek views and forks,
// confined below the workspace root (Hosted-Tenant-Isolation §"The server's own
// filesystem").
pub mod executor_workspace;
// Batch K2c-1 — the guest half of a guest session on a managed host: the hidden
// `ah server guest-runner` that serves one session's pull-RPCs inside its guest.
pub mod guest_runner;
// Batch K2c-1 — the host half: the transport into a session's guest, the guest
// provisioner, and the router that forwards every session-scoped verb.
pub mod guest_sessions;
// SC7 — in-VM `LocalServices` impl that spawns the agent CLI when the
// dispatcher routes an `ExecuteAgent` request to it.
pub mod in_vm_local_services;
// Self-Hosted-Fleet M5 — the executor's recording-upload token, issued by the
// hub over the enrollment's SVID-authenticated connection.
pub mod recording_credentials;
// Batch K1 — the enrollment daemon renews the SVID it redeemed itself, and
// tells the gateway over the live connection.
pub mod svid_renewal;
// Batch K2a — whether the account agent sessions run as can become root, the
// informational label of Executor-Enrollment §3.1.1 (`Hello`, `ah health`).
pub mod session_root_probe;
// Fleet-Session-Archive FSA7 — the executor's half of resuming an archived
// session on an enrolled executor (`ResumeAgent`).
pub mod archived_resume_executor;
// Fleet-Session-Archive FSA7b — the executor's half of resuming a native
// session in its own store, in place (`ResumeAgent` with a native source).
pub mod native_resume_executor;
// Graph-Workflows — the executor's half of a hosted operation execution
// (`ExecuteOperation`): runs an operation's pinned program contained.
pub mod operation_runner;
// LR1 — production ServiceActivator implementations.
pub mod service_activator;
// Durable-Execution-State-and-HA M8b — emergency safety controller: the
// independent stop/terminate path that keeps working during a Postgres outage
// (CostControlCapability mint/verify + resource_generation fencing + the
// SafetyActionStore conditional create + provider idempotency + ledger import
// on recovery). Provider credentials live ONLY here.
pub mod safety_controller;

/// `ah server set-password`: the WebUI sign-in password (Self-Hosted-Fleet §3.9).
pub mod maintenance;
pub mod set_password;
pub mod show_launcher;

pub mod backup_database;
pub mod backup_history_database;
pub mod bootstrap_token;
pub mod db;
pub mod encrypt_database;
pub mod export_key;
pub mod first_start;
pub mod healthcheck;
pub mod import_census;
pub mod restore_barrier;
pub mod tls_internal;

use anyhow::Result;
use clap::{Args, Subcommand};

use crate::agent::access_point::AccessPointArgs;

/// Top-level `ah server` arguments.
///
/// Two invocation modes are accepted:
///
/// 1. **Subcommand mode**: `ah server <subcommand>`. Subcommands are
///    listed in [`ServerCommands`].
/// 2. **Backwards-compatible flat mode**: `ah server <access-point-flags>`
///    (no subcommand). This is the historical form documented in
///    scripts and the E2E test design; it is equivalent to
///    `ah server start <flags>`.
#[derive(Debug, Clone, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct ServerArgs {
    /// Optional subcommand selector. When omitted, all flat flags are
    /// forwarded to the access-point (`start`) handler.
    #[command(subcommand)]
    pub command: Option<ServerCommands>,

    /// Flat access-point flags (legacy form: `ah server --bind … --port …`).
    #[command(flatten)]
    pub access_point: AccessPointArgs,
}

// Lint allowance: the variants are clap subcommand wrappers; the size
// asymmetry reflects the surface of each subcommand. Boxing would force
// extra heap allocations on every CLI invocation with no measurable
// benefit since only one variant is ever constructed per process.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Subcommand)]
pub enum ServerCommands {
    /// Start the Agent Harbor access-point server (default invocation).
    Start(AccessPointArgs),
    /// Start only the fail-closed production executor-gateway role.
    #[command(name = "executor-gateway")]
    ExecutorGateway(AccessPointArgs),
    /// Run the per-host enrollment-daemon (M9 skeleton).
    ///
    /// Reads `$STATE/agent-harbor/enrollment-daemon/enrollments.toml`
    /// and serves the control-socket protocol used by
    /// `ah login {reload,status,pause,resume,…}`. The actual QUIC
    /// connection pool lands in M10; M9 ships the CLI surface and
    /// hot-reload plumbing.
    #[command(name = "enrollment-agent")]
    EnrollmentAgent(enrollment_agent::EnrollmentAgentArgs),
    /// Run the key-custody broker (Linux): the `ExecStart` of the NixOS
    /// module's `ah-key-custody.service`. With `--decision-keys` it holds
    /// approval front-ends' decision keys in the TPM and signs only after
    /// polkit has authenticated the person
    /// (`specs/Interactive-Login-Requests.md` APR-AREQ13 to APR-AREQ15).
    #[command(name = "key-custody", hide = true)]
    KeyCustody(key_custody::KeyCustodyArgs),
    /// BI2 — Phase-1 oneshot. The `ExecStart` of
    /// `ah-bootstrap.service` (Linux) and the equivalent macOS
    /// `LaunchDaemon`. NOT user-facing; invoked by systemd / launchd at
    /// first boot to read the cloud-delivered bootstrap payload, seed
    /// the enrollment registry, and trigger `ah-enrollment-daemon.service`.
    #[command(name = "bootstrap-from-carrier", hide = true)]
    BootstrapFromCarrier(bootstrap_from_carrier::BootstrapFromCarrierArgs),
    /// SC21 E1+E2 — Internal wrapper: drop to a non-privileged Unix
    /// user (setgroups/setgid/setuid) then `execve` the target
    /// binary. Invoked by the in-VM `InVmLocalServices::execute_agent`
    /// path so the agent process runs as `agent` even though the
    /// recorder's LaunchDaemon runs as `ah-enroll`. NOT user-facing.
    #[cfg(unix)]
    #[command(name = "drop-privs-exec", hide = true)]
    DropPrivsExec(drop_privs_exec::DropPrivsExecArgs),
    /// M13 — Internal wrapper, the Windows counterpart of
    /// `drop-privs-exec`: obtain a primary token for the resolved user
    /// by duplicating their existing logon session's (no stored
    /// credential), load their profile so agent state lands in their
    /// home rather than the service account's, and
    /// `CreateProcessAsUserW` the agent. Invoked by
    /// `InVmLocalServices::execute_agent` so a service-hosted daemon
    /// never runs an agent as LocalSystem. NOT user-facing.
    #[cfg(windows)]
    #[command(name = "run-as-user", hide = true)]
    RunAsUser(run_as_user::RunAsUserArgs),
    /// SC8 — Internal helper: read agent-native session files as the
    /// agent user and stream parsed session events as JSON lines on
    /// stdout. Invoked by the in-VM enrollment daemon through
    /// `drop-privs-exec` so private `0600` agent transcripts stay
    /// private to the agent account while the daemon remains the only
    /// process that uploads AHR frames to the host.
    #[command(name = "native-session-events", hide = true)]
    NativeSessionEvents(in_vm_local_services::NativeSessionEventsArgs),
    /// SC33 — Internal helper: collect requested agent output files as JSON.
    /// Invoked by the in-VM enrollment daemon through `drop-privs-exec` so
    /// AgentHarborFS/FUSE workspace reads happen as the same user that ran the agent.
    #[command(name = "collect-output-files", hide = true)]
    CollectOutputFiles(in_vm_local_services::CollectOutputFilesArgs),
    /// Internal helper: read one workspace file as JSON.
    ///
    /// The in-VM enrollment daemon uses this through `drop-privs-exec` for
    /// live session file preview. Agent homes are intentionally private, so the
    /// control process must not read workspace files directly when it is not
    /// already the agent user.
    #[command(name = "read-workspace-file", hide = true)]
    ReadWorkspaceFile(in_vm_local_services::ReadWorkspaceFileArgs),
    /// Internal helper: perform one hosted workspace operation (JSON on
    /// stdin, JSON on stdout).
    ///
    /// The executor daemon runs it through `drop-privs-exec` (Unix) or
    /// `run-as-user` (Windows) so a tenant's workspace operation runs as the
    /// session's own identity, never with the daemon's privilege
    /// (`specs/Executor-Enrollment.md` §6.9).
    #[command(name = "workspace-op", hide = true)]
    WorkspaceOp(executor_workspace::WorkspaceOpArgs),
    #[command(name = "guest-runner", hide = true)]
    GuestRunner(guest_runner::GuestRunnerArgs),
    /// SC22 C2 — Install the unified Agent Harbor server as a macOS
    /// LaunchAgent (per-user) or LaunchDaemon (system-wide). Copies
    /// `com.agent-harbor.server.plist` into the matching launchd
    /// search directory and `launchctl bootstrap`s it.
    #[cfg(target_os = "macos")]
    #[command(name = "install")]
    Install(install::InstallArgs),
    /// "Start Agent Harbor automatically when this computer starts."
    ///
    /// Activates the per-user login registration. Writes into the user's own
    /// login items, so it never prompts for a password.
    Autostart(crate::daemon::modes::AutostartArgs),
    /// "Let me start tasks on this computer from anywhere."
    ///
    /// Sets `daemon.accept-remote-tasks` and asks the running server to
    /// reconcile now. A config key and a data row; no unit, no privilege.
    #[command(name = "remote-tasks")]
    RemoteTasks(crate::daemon::modes::RemoteTasksArgs),
    /// Show the resident launcher (the Background Process's window).
    ///
    /// For a keybinding on desktops that cannot register a global shortcut
    /// (GNOME on Wayland), and for when `background.quick-launch-shortcuts` is
    /// off. Fails when no Background Process is running; starts nothing.
    #[command(name = "show-launcher")]
    ShowLauncher(show_launcher::ShowLauncherArgs),
    /// Print whether the server is running based on the PID file.
    Status(crate::daemon::status::StatusArgs),
    /// Activate an installed Agent Harbor version and hand off a running server.
    #[command(name = "activate-installed-version")]
    ActivateInstalledVersion(crate::daemon::activate::ActivateInstalledVersionArgs),
    /// Clean up an installed version after live references drain.
    #[command(name = "cleanup-installed-version")]
    CleanupInstalledVersion(crate::daemon::activate::CleanupInstalledVersionArgs),
    /// Compatibility alias for pre-installed-version package hooks.
    #[command(name = "activate-root", hide = true)]
    ActivateRoot(crate::daemon::activate::ActivateRootArgs),
    /// Measure the server's RSS, FD, thread, and idle CPU footprint.
    Footprint(crate::daemon::footprint::FootprintArgs),
    /// Set the password the hub's WebUI signs in with (Self-Hosted-Fleet
    /// §3.9). Reads it from a file, the terminal or standard input, never from
    /// an argument or an environment variable; stores only its hash.
    #[command(name = "set-password")]
    SetPassword(set_password::SetPasswordArgs),
    /// Offline maintenance of `daemon.sqlite` (drop the migrated legacy
    /// history tables, `VACUUM`), for a stopped server.
    Maintenance(maintenance::MaintenanceArgs),
    /// Generate (`--init`) or show the one-time token with which a freshly
    /// booted self-hosted hub is claimed by its owner
    /// (`ah login --server <url> --bootstrap-token <token>`).
    #[command(name = "bootstrap-token")]
    BootstrapToken(bootstrap_token::BootstrapTokenArgs),
    /// Write an online, consistent copy of `daemon.sqlite` with `VACUUM
    /// INTO`, keyed as the file is: an encrypted database's copy is encrypted
    /// under the same daemon key (the fleet hub's snapshot unit runs it).
    #[command(name = "backup-database")]
    BackupDatabase(backup_database::BackupDatabaseArgs),
    /// The hub's database across backends: `ah server db migrate` copies a
    /// SQLite (SQLCipher) database into PostgreSQL, keeps it in step, verifies
    /// it and copies back for a rollback (FHA-M5).
    Db(db::DbArgs),
    /// Count the imported sessions in `daemon.sqlite` per origin and agent
    /// (FSA8's server census), opening the file read-only and keyed as
    /// `backup-database` does. Changes nothing.
    #[command(name = "import-census")]
    ImportCensus(import_census::ImportCensusArgs),
    /// Convert an existing plaintext `daemon.sqlite` to encryption at rest
    /// under the daemon key: the gated, operator-run step (no start converts
    /// a database). Needs a new backup path, a key escrow outside the
    /// database's directory, and the server stopped.
    #[command(name = "encrypt-database")]
    EncryptDatabase(encrypt_database::EncryptDatabaseArgs),
    /// Write the daemon key age-encrypted to the given recipients, with its
    /// fingerprint beside it: the escrow a workstation commits to the infra
    /// repository as an agenix secret before `encrypt-database
    /// --key-escrow-declared` (SDS-AREQ15).
    #[command(name = "export-key")]
    ExportKey(export_key::ExportKeyArgs),
    /// Write an online, consistent copy of a hub's `history.sqlite` with
    /// `VACUUM INTO`, encrypted under the same history key, derived from the
    /// master key file given with `--key-file` (read only; never printed).
    #[command(name = "backup-history-database")]
    BackupHistoryDatabase(backup_history_database::BackupHistoryDatabaseArgs),
    /// Create or renew the hub's internal TLS root CA and server certificate
    /// (`tls_mode = "internal-ca"`) and print the root's SHA-256 SPKI
    /// fingerprint, the `_fp_` suffix of the bootstrap token.
    #[command(name = "tls-internal")]
    TlsInternal(tls_internal::TlsInternalArgs),
    /// The durable database-restore barrier of a hub on PostgreSQL: `raise`
    /// (the restore hook's command), `status`, and the operator's `approve`
    /// (Durable-Execution-State-and-HA.md § 3).
    #[command(name = "restore-barrier")]
    RestoreBarrier(restore_barrier::RestoreBarrierArgs),
    /// Decision A of the cloud launchers: at boot, read the launcher's
    /// `/etc/ah/hub-launcher.env`, select the TLS mode and the database of the
    /// OSS Hub appliance, record the choice on the data volume and publish it
    /// as markers on tmpfs. The `ExecStart` of `ah-hub-selection.service`.
    /// NOT user-facing.
    #[cfg(unix)]
    #[command(name = "hub-select", hide = true)]
    HubSelect(hub_select::HubSelectArgs),
    /// The probe of the hub's container image: `GET /api/v1/healthz` on the
    /// local listener, verified against the hub's internal root; exit 0 only
    /// when healthy. NOT user-facing.
    #[command(name = "healthcheck", hide = true)]
    Healthcheck(healthcheck::HealthcheckArgs),
}

impl ServerArgs {
    /// The PID file of the daemon this command runs, when that daemon is the
    /// per-user daemon that takes in-place hand-overs (`ah server start
    /// --no-access-point-loop` without a fleet listener). `main` runs the
    /// in-place hand-over's startup step for it before anything else
    /// (`ah_server::exec_handover::startup`).
    pub fn in_place_daemon_pid_file(&self) -> Option<std::path::PathBuf> {
        let args = match &self.command {
            Some(ServerCommands::Start(args)) => args,
            None => &self.access_point,
            Some(_) => return None,
        };
        (args.no_access_point_loop && args.fleet_listen.is_none())
            .then(|| crate::daemon::resolve_pid_file_path(args.pid_file.as_deref()))
    }

    /// Whether this command logs to stderr rather than to the server's log
    /// file: `restore-barrier`. The database manager runs `raise` as its
    /// restore hook, under its own service user, whose home need not be
    /// writable; the hook's messages belong in the caller's log (the database
    /// manager's journal), and an unwritable log directory must not fail a
    /// restore. An explicit `--log-file`, `--log-dir` or `AH_LOG_FILE` still
    /// selects a file.
    pub fn logs_to_stderr(&self) -> bool {
        matches!(self.command, Some(ServerCommands::RestoreBarrier(_)))
    }

    /// Whether this is the per-user startup service: `ah server start
    /// --at-startup`, or the flat form with the same flag.
    pub fn is_startup_service(&self) -> bool {
        match &self.command {
            Some(ServerCommands::Start(args)) => args.at_startup,
            None => self.access_point.at_startup,
            Some(_) => false,
        }
    }
}

/// What the startup service prints when the configuration that holds
/// `daemon.autostart` cannot be loaded, before it exits 0.
///
/// The setting is unknown, and the service reads an unknown setting as off,
/// exactly as it reads an absent one: a malformed file is the user's to fix,
/// and failing would make a supervisor that restarts failures (launchd's
/// `KeepAlive = { SuccessfulExit = false; }`, systemd's `Restart=on-failure`)
/// retry a start that cannot succeed until the file changes.
pub fn startup_service_unreadable_config_message(error: &anyhow::Error) -> String {
    format!(
        "run at startup is treated as off because the configuration could not be loaded \
         ({error:#}), so the startup service exits without starting a daemon; fix the \
         configuration, then any `ah` command starts one on demand"
    )
}

impl ServerArgs {
    pub async fn run(self, config: &crate::config::ConfigResult, json: bool) -> Result<()> {
        match self.command {
            Some(ServerCommands::Start(args)) => run_server_start(args, config).await,
            Some(ServerCommands::ExecutorGateway(args)) => args.run_executor_gateway().await,
            Some(ServerCommands::EnrollmentAgent(args)) => args.run().await,
            Some(ServerCommands::KeyCustody(args)) => args.run().await,
            Some(ServerCommands::BootstrapFromCarrier(args)) => args.run().await,
            #[cfg(unix)]
            Some(ServerCommands::DropPrivsExec(args)) => args.run().await,
            #[cfg(windows)]
            Some(ServerCommands::RunAsUser(args)) => args.run().await,
            Some(ServerCommands::NativeSessionEvents(args)) => args.run().await,
            Some(ServerCommands::CollectOutputFiles(args)) => args.run().await,
            Some(ServerCommands::ReadWorkspaceFile(args)) => args.run().await,
            Some(ServerCommands::WorkspaceOp(args)) => args.run().await,
            Some(ServerCommands::GuestRunner(args)) => args.run().await,
            #[cfg(target_os = "macos")]
            Some(ServerCommands::Install(args)) => args.run().await,
            Some(ServerCommands::Autostart(args)) => args.run(config, json).await,
            Some(ServerCommands::RemoteTasks(args)) => args.run(config, json).await,
            Some(ServerCommands::ShowLauncher(args)) => args.run().await,
            Some(ServerCommands::Status(args)) => args.run(json).await,
            Some(ServerCommands::ActivateInstalledVersion(args)) => args.run().await,
            Some(ServerCommands::CleanupInstalledVersion(args)) => args.run().await,
            Some(ServerCommands::ActivateRoot(args)) => args.run().await,
            Some(ServerCommands::Footprint(args)) => args.run().await,
            Some(ServerCommands::SetPassword(args)) => args.run(config).await,
            Some(ServerCommands::Maintenance(args)) => args.run().await,
            Some(ServerCommands::BootstrapToken(args)) => args.run().await,
            Some(ServerCommands::BackupDatabase(args)) => args.run().await,
            Some(ServerCommands::Db(args)) => args.run().await,
            Some(ServerCommands::ImportCensus(args)) => args.run().await,
            Some(ServerCommands::EncryptDatabase(args)) => args.run().await,
            Some(ServerCommands::ExportKey(args)) => args.run().await,
            Some(ServerCommands::BackupHistoryDatabase(args)) => args.run().await,
            Some(ServerCommands::TlsInternal(args)) => args.run().await,
            Some(ServerCommands::RestoreBarrier(args)) => args.run().await,
            #[cfg(unix)]
            Some(ServerCommands::HubSelect(args)) => args.run().await,
            Some(ServerCommands::Healthcheck(args)) => args.run().await,
            // Backwards-compatible flat form `ah server <access-point-flags>`:
            // identical to `ah server start <flags>`, so apply the same
            // SC2 unified-server defaults.
            None => run_server_start(self.access_point, config).await,
        }
    }
}

/// `ah server start` (and its flat form): the startup service's run-at-startup
/// gate first, then the SC2 unified-server defaults.
///
/// The gate runs before anything else — before the instance lock, a socket or
/// the PID file — so a service whose user turned run at startup off leaves no
/// trace and exits 0, which its supervisor does not restart
/// (`crate::daemon::runtime::startup_service_should_exit`).
async fn run_server_start(
    mut args: AccessPointArgs,
    config: &crate::config::ConfigResult,
) -> Result<()> {
    // A start an `ah` command asked launchd for (DMI-AREQ1 decision D6,
    // `crate::daemon::launchd_start`): it runs whatever the run-at-startup
    // setting says, and a hand-over takes over the daemon the request names
    // through the hot-upgrade successor path. Only the startup service reads
    // requests; launchd starts nothing else.
    let launchd_request = if args.at_startup {
        crate::daemon::launchd_start::take_launchd_request(&crate::daemon::resolve_pid_file_path(
            args.pid_file.as_deref(),
        ))
    } else {
        None
    };
    if let Some(request) = &launchd_request {
        let pid_file = crate::daemon::resolve_pid_file_path(args.pid_file.as_deref());
        if let Some(predecessor) =
            crate::daemon::launchd_start::predecessor_to_take_over(&pid_file, request)
        {
            tracing::info!(
                predecessor,
                "launchd started this daemon to take over from one started outside launchd"
            );
            args.upgrade_from = Some(pid_file);
        }
    }
    // An image started by an in-place exec (the new build, or the previous
    // one after a failed hand-over) continues the daemon that was running:
    // whatever started that one decided already.
    let exit_message = if launchd_request.is_some()
        || crate::daemon::exec_in_place::started_by_exec()
    {
        None
    } else {
        crate::daemon::runtime::startup_service_should_exit(args.at_startup, &config.resolved_json)
    };
    if let Some(message) = exit_message {
        use std::io::Write as _;
        tracing::info!(message, "startup service exiting");
        // The supervisor's journal is where the user looks; a write that
        // fails there has nowhere better to go, so it is not an error.
        let _ = writeln!(std::io::stderr(), "{message}");
        // Self-Hosted-Fleet.md §3.2.1: a declaration does not imply run at
        // startup. Say so where the operator of a headless host will look.
        let declared = crate::fleet::declared::DeclaredEnrollments::from_config(config);
        if !declared.entries.is_empty() {
            let names: Vec<&str> =
                declared.entries.iter().map(|decl| decl.catalog_name.as_str()).collect();
            let note = format!(
                "the configuration declares a fleet enrollment (enroll = true for {}), which \
                 this host keeps only while its daemon runs: set daemon.autostart = true",
                names.join(", ")
            );
            tracing::warn!(note = %note, "startup service exiting beside a declared enrollment");
            let _ = writeln!(std::io::stderr(), "{note}");
        }
        return Ok(());
    }
    // The startup service beside a hand-over in progress: the hand-over
    // decides which daemon serves, so the service exits successfully at once
    // rather than queue behind the instance lock and take it from a failing
    // successor (Auto-Daemonization.md § Toggling afterwards, "A hand-over in
    // progress"). Exit 0, as beside a serving daemon (`startup_service_outcome`).
    if args.at_startup
        && args.upgrade_from.is_none()
        && launchd_request.is_none()
        && !crate::daemon::exec_in_place::started_by_exec()
    {
        let pid_file = crate::daemon::resolve_pid_file_path(args.pid_file.as_deref());
        if let Some(successor) = crate::daemon::handover::handover_in_progress(&pid_file) {
            use std::io::Write as _;
            let message = format!(
                "a hand-over to daemon pid {successor} is in progress for {}; the startup \
                 service exits rather than start a second daemon beside it",
                pid_file.display()
            );
            tracing::info!(%message, "startup service exiting");
            let _ = writeln!(std::io::stderr(), "{message}");
            return Ok(());
        }
    }
    // Under a unit with `Delegate=yes` (the packaged per-user service), the
    // daemon moves into the unit's `daemon` leaf, so the unit holds no
    // process and a runner it forks can make its session cgroups beside it
    // (`ah_proc_contain::linux::delegation`, Agent Session Supervision §5).
    #[cfg(target_os = "linux")]
    match ah_proc_contain::linux::delegation::enter_daemon_leaf(
        &ah_proc_contain::linux::delegation::SystemctlDelegation,
    ) {
        Ok(Some(leaf)) => {
            tracing::info!(leaf = %leaf.display(), "the daemon entered its cgroup leaf")
        }
        Ok(None) => {}
        Err(reason) => tracing::warn!(%reason, "the daemon could not enter its cgroup leaf"),
    }
    let at_startup = args.at_startup;
    let result = apply_server_start_defaults(with_server_config(args, config)).run().await;
    startup_service_outcome(at_startup, result)
}

/// The startup service's exit beside a daemon that is already serving.
///
/// An on-demand start that finds the instance lock held fails with
/// `DaemonAlreadyRunning`, which `main` maps to exit status 3. The startup
/// service (`--at-startup`) instead ends with success, 0: the daemon it would
/// have started is already serving, so the service has nothing left to do.
/// Exit 0 is what lets launchd keep the LaunchAgent's
/// `KeepAlive = { SuccessfulExit = false; }`, which restarts only a job that
/// exited unsuccessfully, i.e. a real crash: launchd has no counterpart of
/// systemd's `SuccessExitStatus=` with which to exempt status 3. The unit's
/// `SuccessExitStatus=3` stays, for units written before this.
fn startup_service_outcome(at_startup: bool, result: Result<()>) -> Result<()> {
    match result {
        Err(error)
            if at_startup
                && error
                    .downcast_ref::<crate::daemon::runtime::DaemonAlreadyRunning>()
                    .is_some() =>
        {
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr(),
                "{error:#}; the startup service has nothing to start, so it exits successfully"
            );
            Ok(())
        }
        other => other,
    }
}

/// Hand `ah server start` the server keys of the configuration `ah` loaded
/// (global `--config` included), so the REST stack applies them exactly as
/// `ah-rest-server --config` applies its TOML file's.
fn with_server_config(
    mut args: AccessPointArgs,
    config: &crate::config::ConfigResult,
) -> AccessPointArgs {
    args.server_llm_proxy = Some(crate::llm_proxy_client::server_llm_proxy_section(config));
    args
}

/// Fill in SC2 defaults so `ah server start` boots a complete loopback
/// workstation when called with no flags: it should bring up both the
/// REST listener and the fleet QUIC service in one process. The
/// per-mode hidden access-point alias (`ah agent access-point`) does
/// NOT call this helper, so its existing fleet-less behavior is
/// unchanged.
///
/// SC2 (B): the auto-daemonization spawner invokes
/// `ah server start --no-access-point-loop` and explicitly does NOT
/// want the fleet QUIC listener; that path skips the default to keep
/// the spawned process identical to the legacy `ah daemon serve`.
fn apply_server_start_defaults(mut args: AccessPointArgs) -> AccessPointArgs {
    if args.no_access_point_loop {
        return args;
    }
    if args.fleet_listen.is_none() {
        // 127.0.0.1:0 lets the OS pick a free port. Production
        // deployments that want a stable fleet address still pass
        // `--fleet-listen 0.0.0.0:4433` (or similar) explicitly.
        args.fleet_listen = Some("127.0.0.1:0".to_string());
    }
    args
}
